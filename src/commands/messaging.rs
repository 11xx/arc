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
                println!("  +{omitted} more: arc list --debt");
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

/// Display unowned branches, cleanup-candidate merged branches, and unowned
/// worktrees, capping each section to `limit` entries with a `(+N more)` note.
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
        let dirt = match (usage.dirty_files, usage.untracked_files) {
            (Some(0), Some(0)) => String::new(),
            (Some(dirty), Some(untracked)) => {
                format!("  {dirty} uncommitted, {untracked} untracked")
            }
            _ => "  uncommitted work unread".to_string(),
        };
        println!(
            "  {}  {}  {}{dirt}",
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
/// Maximum number of closed host-owned T3 worktree residue rows shown inline
/// in default `arc catchup` text output unless `--all` is passed.
const CATCHUP_T3_RESIDUE_LIMIT: usize = 5;
const CATCHUP_SIBLING_RENDER_LIMIT: usize = 5;

/// Closed change whose recorded host-owned T3 worktree path still exists on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct T3CheckoutResidue {
    change_id: String,
    branch: String,
    path: String,
    outcome: &'static str,
    hint: &'static str,
}

fn collect_t3_checkout_residue(states: &BTreeMap<String, ChangeState>) -> Vec<T3CheckoutResidue> {
    let mut residue = Vec::new();
    for state in states.values() {
        if state.closure.is_none() {
            continue;
        }
        let Some(wt_raw) = state.worktree.as_deref() else {
            continue;
        };
        let wt_path = Path::new(wt_raw);
        if !wt_path.is_dir() {
            continue;
        }
        let host_owned = state.checkout_host.as_deref() == Some("t3")
            || (!state.worktree_created && crate::host::t3::is_linked_worktree(wt_path, wt_path));
        if !host_owned {
            continue;
        }
        let outcome = match state.closure.as_ref().map(|c| c.outcome) {
            Some(crate::model::Closure::Integrated) => "integrated",
            Some(crate::model::Closure::Abandoned) => "abandoned",
            Some(crate::model::Closure::Superseded) => "superseded",
            None => "closed",
        };
        residue.push(T3CheckoutResidue {
            change_id: state.change_id.clone(),
            branch: state.branch.clone(),
            path: wt_raw.to_string(),
            outcome,
            hint: "settle the T3 thread to release",
        });
    }
    residue
}

fn render_t3_checkout_residue(rows: &[T3CheckoutResidue], all: bool) {
    if rows.is_empty() {
        return;
    }
    println!("t3 checkout residue ({}):", rows.len());
    let shown = if all {
        rows.len()
    } else {
        rows.len().min(CATCHUP_T3_RESIDUE_LIMIT)
    };
    for row in rows.iter().take(shown) {
        println!(
            "  {}  {}  {}  {}",
            row.change_id, row.branch, row.path, row.hint
        );
    }
    let omitted = rows.len().saturating_sub(shown);
    if omitted > 0 {
        println!("  (+{omitted} more: arc catchup --all)");
    }
}

pub(crate) fn change_matches_exact_link(state: &ChangeState, current_link: &str) -> bool {
    let matches = |link: Option<&str>| {
        link.is_some_and(|raw| crate::host::t3::exact_session_link_matches(raw, current_link))
    };
    if matches(state.opened_session_link.as_deref()) {
        return true;
    }
    if state
        .patchsets
        .iter()
        .any(|p| matches(p.session_link.as_deref()))
    {
        return true;
    }
    if state
        .briefs
        .iter()
        .any(|b| matches(b.session_link.as_deref()))
    {
        return true;
    }
    if state
        .messages
        .iter()
        .any(|m| matches(m.session_link.as_deref()))
    {
        return true;
    }
    if state
        .changelog
        .as_ref()
        .is_some_and(|c| matches(c.session_link.as_deref()))
    {
        return true;
    }
    state
        .debt
        .as_ref()
        .is_some_and(|d| matches(d.session_link.as_deref()))
}

fn journal_files_matching_exact_link(cwd: &Path, current_link: &str) -> BTreeSet<String> {
    let Ok(dir) = crate::journal::resolve_dir(cwd) else {
        return BTreeSet::new();
    };
    let Ok(events) = crate::journal::read_events(&dir) else {
        return BTreeSet::new();
    };
    let mut files = BTreeSet::new();
    for event in &events {
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Ok(value) = serde_json::to_value(event) else {
            continue;
        };
        if value["session_link"]
            .as_str()
            .is_some_and(|raw| crate::host::t3::exact_session_link_matches(raw, current_link))
        {
            files.insert(file.to_owned());
        }
    }
    files
}

fn mark_and_sort_json_rows(arr: &mut [serde_json::Value], key: &str, matches: &BTreeSet<String>) {
    if matches.is_empty() || arr.is_empty() {
        return;
    }
    let mut marked_any = false;
    for item in arr.iter_mut() {
        if item[key].as_str().is_some_and(|id| matches.contains(id)) {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("current_thread".to_string(), serde_json::Value::Bool(true));
                marked_any = true;
            }
        }
    }
    if marked_any {
        arr.sort_by_key(|item| !item["current_thread"].as_bool().unwrap_or(false));
    }
}

fn mark_current_thread_in_ledger_json(ledger: &mut serde_json::Value, matches: &BTreeSet<String>) {
    if matches.is_empty() {
        return;
    }
    for bucket in [
        "needs-review",
        "iterating",
        "changes-requested",
        "ready-to-integrate",
        "blocked",
        "held",
        "in-progress",
        "stalled",
        "opened",
        "debt-owed",
        "unclassified",
    ] {
        if let Some(arr) = ledger
            .get_mut(bucket)
            .and_then(serde_json::Value::as_array_mut)
        {
            mark_and_sort_json_rows(arr, "change_id", matches);
        }
    }
}

fn mark_current_thread_in_journal_json(
    journal: &mut serde_json::Value,
    matches: &BTreeSet<String>,
) {
    if matches.is_empty() {
        return;
    }
    for bucket in ["open", "later", "feature_requests", "feedback", "pending"] {
        if let Some(arr) = journal
            .get_mut(bucket)
            .and_then(serde_json::Value::as_array_mut)
        {
            mark_and_sort_json_rows(arr, "file", matches);
        }
    }
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize)]
struct SiblingActivityRow {
    project: String,
    anchor: String,
    open_changes: usize,
    #[serde(skip_serializing_if = "is_zero_usize")]
    thread_open_changes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    thread_handoffs: Vec<String>,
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

pub(crate) fn sibling_ledger_root_no_spawn(
    cfg: &crate::config::Config,
    anchor: &Path,
) -> Option<PathBuf> {
    if let Some(common) = git_common_dir_no_spawn(anchor) {
        return Some(crate::store::Store::root_for_common_dir(cfg, &common));
    }
    cfg.data_root
        .as_ref()
        .map(|root| root.join(crate::config::path_slug(anchor)))
}

fn sort_sibling_activity_rows(rows: &mut [SiblingActivityRow]) {
    rows.sort_by(|a, b| {
        let a_thread = a.thread_open_changes > 0 || !a.thread_handoffs.is_empty();
        let b_thread = b.thread_open_changes > 0 || !b.thread_handoffs.is_empty();
        b_thread
            .cmp(&a_thread)
            .then_with(|| b.thread_open_changes.cmp(&a.thread_open_changes))
            .then_with(|| b.thread_handoffs.len().cmp(&a.thread_handoffs.len()))
            .then_with(|| b.open_changes.cmp(&a.open_changes))
            .then_with(|| a.project.cmp(&b.project))
    });
}

/// Best-effort scan for open changes and `[this thread]` handoffs in sibling
/// registered projects sharing the same parent directory. When no active T3
/// thread link is present, runs only when the current project has zero open
/// changes; when `current_t3_link` is set, always scans all reachable siblings
/// so `[this thread]` cross-project work surfaces ahead of non-thread siblings.
/// Spawns zero `git` subprocesses and respects sandbox confinement.
fn collect_sibling_activity(
    ctx: &Ctx,
    states: &BTreeMap<String, ChangeState>,
    current_t3_link: Option<&str>,
) -> (Vec<SiblingActivityRow>, Vec<(String, Vec<String>)>) {
    let current_has_open = states.values().any(|state| state.closure.is_none());
    if current_has_open && current_t3_link.is_none() {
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
    for project in discovery.projects {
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
        let mut open_changes = 0usize;
        let mut thread_open_changes = 0usize;
        if let Some(ledger_root) = sibling_ledger_root_no_spawn(&cfg, anchor) {
            if crate::config::admits_path(&current_root, &ledger_root) {
                if let Ok(Some(sibling_store)) =
                    crate::store::Store::open_at_for(&ledger_root, anchor)
                {
                    if let Ok((sibling_states, warnings)) =
                        sibling_store.readable_orientation_states_with_warnings_shared()
                    {
                        if !warnings.is_empty() {
                            sibling_warnings.push((project.label(), (*warnings).clone()));
                        }
                        for state in sibling_states.values().filter(|s| s.closure.is_none()) {
                            open_changes += 1;
                            if current_t3_link
                                .is_some_and(|link| change_matches_exact_link(state, link))
                            {
                                thread_open_changes += 1;
                            }
                        }
                    }
                }
            }
        }
        let thread_handoffs: Vec<String> = current_t3_link
            .map(|link| {
                crate::journal::unconsumed_thread_handoffs_in(&project.journal_dir, link)
                    .into_iter()
                    .map(|(file, _)| file)
                    .collect()
            })
            .unwrap_or_default();

        let has_thread_activity = thread_open_changes > 0 || !thread_handoffs.is_empty();
        let include = if current_has_open {
            has_thread_activity
        } else {
            open_changes > 0 || has_thread_activity
        };
        if include {
            rows.push(SiblingActivityRow {
                project: project.label(),
                anchor: anchor.display().to_string(),
                open_changes,
                thread_open_changes,
                thread_handoffs,
            });
        }
    }
    sort_sibling_activity_rows(&mut rows);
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
    if total_open == 0 {
        println!(
            "sibling activity ({} {proj_word} with unconsumed handoffs in this thread; arc workspace backlog --here):",
            rows.len()
        );
        render_sibling_activity_rows(rows, all);
        return;
    }
    println!(
        "sibling activity ({total_open} open across {} {proj_word} — arc workspace backlog --here):",
        rows.len()
    );
    render_sibling_activity_rows(rows, all);
}

fn render_sibling_activity_rows(rows: &[SiblingActivityRow], all: bool) {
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
        let mut extras = Vec::new();
        if row.thread_open_changes > 0 {
            extras.push(format!("{} in this thread", row.thread_open_changes));
        }
        if let Some(latest_handoff) = row.thread_handoffs.first() {
            extras.push(format!("handoff {latest_handoff}"));
        }
        if extras.is_empty() {
            println!("  {}: {} open {word}", row.project, row.open_changes);
        } else {
            println!(
                "  {}: {} open {word} ({}) [this thread]",
                row.project,
                row.open_changes,
                extras.join(", ")
            );
        }
    }
    let omitted = rows.len().saturating_sub(shown);
    if omitted > 0 {
        println!("  (+{omitted} more: arc workspace backlog --here)");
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
    let mut shown_artifacts = 0usize;
    for row in &disposition.artifacts {
        if shown >= cap {
            break;
        }
        shown += 1;
        shown_artifacts += 1;
        let title = row
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| format!("  {t}"))
            .unwrap_or_default();
        let mut meta = vec![
            format!("{}d", row.age_days),
            if row.claimed { "claimed" } else { "unclaimed" }.to_string(),
        ];
        if !row.supersession_candidates.is_empty() {
            meta.push(format!(
                "cited by {}",
                row.supersession_candidates.join(", ")
            ));
        }
        println!("  {}  {}{title} ({})", row.kind, row.file, meta.join(", "));
    }
    if shown_artifacts > 0 {
        println!(
            "  artifact actions: arc claim <file> | arc journal consume <file> --outcome done|superseded"
        );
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

fn format_session_discovery_errors(errors: &[String], all: bool) -> Vec<String> {
    if all {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for error in errors {
            if seen.insert(error.as_str()) {
                out.push(format!("  sessions: {error}"));
            }
        }
        return out;
    }
    let mut seen_bounds: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut bounds: Vec<String> = Vec::new();
    let mut seen_other: BTreeSet<&str> = BTreeSet::new();
    let mut other: Vec<&str> = Vec::new();
    for error in errors {
        if let Some((harness, count)) = parse_scan_bound_error(error) {
            if seen_bounds.insert((harness, count)) {
                bounds.push(format!("{harness}: {count}"));
            }
        } else if seen_other.insert(error.as_str()) {
            other.push(error.as_str());
        }
    }
    let mut out = Vec::new();
    if !bounds.is_empty() {
        out.push(format!(
            "  sessions: scan bound reached ({}); ranking may omit older sessions",
            bounds.join(", ")
        ));
    }
    for error in other {
        out.push(format!("  sessions: {error}"));
    }
    out
}

fn render_session_discovery_errors(errors: &[String], all: bool) {
    for line in format_session_discovery_errors(errors, all) {
        println!("{line}");
    }
}

fn is_substantive_session(row: &crate::session_store::RecentSession) -> bool {
    row.has_recorded_activity
        || row.journal_items > 0
        || !row.handoffs.is_empty()
        || !row.conclusions.is_empty()
        || row.workbench_acts > 0
}

/// Select the sessions displayed in `arc catchup` text output.
///
/// In default non-`--all` mode, hides the invoking session when any other
/// session is available and reserves at least `limit.saturating_sub(1)` slots
/// (when available) for substantive sessions so bursts of 0-item
/// recording-only subagents cannot evict prior lead sessions. When no other
/// session exists, falls back to keeping a substantive non-brand-new invoking
/// session so single-session repos still show recorded handoffs and journal
/// items.
fn select_displayed_sessions(
    recent_sessions: &[crate::session_store::RecentSession],
    limit: usize,
    all: bool,
) -> Vec<&crate::session_store::RecentSession> {
    if limit == 0 {
        return Vec::new();
    }
    if all {
        return recent_sessions.iter().take(limit).collect();
    }
    let mut candidates: Vec<&crate::session_store::RecentSession> = recent_sessions
        .iter()
        .filter(|row| !row.current && !row.is_brand_new_invoking())
        .collect();
    if candidates.is_empty() {
        candidates = recent_sessions
            .iter()
            .filter(|row| {
                row.current && !row.is_brand_new_invoking() && is_substantive_session(row)
            })
            .collect();
    }
    let substantive_count = candidates
        .iter()
        .filter(|row| is_substantive_session(row))
        .count();
    let reserve = limit.saturating_sub(1).max(1).min(limit);
    let max_non_substantive = limit.saturating_sub(substantive_count.min(reserve));
    let mut selected = Vec::with_capacity(limit.min(candidates.len()));
    let mut non_substantive_taken = 0usize;
    for row in candidates {
        if selected.len() >= limit {
            break;
        }
        if is_substantive_session(row) {
            selected.push(row);
        } else if non_substantive_taken < max_non_substantive {
            selected.push(row);
            non_substantive_taken += 1;
        }
    }
    selected
}

#[derive(Serialize)]
struct CatchupSession<'a> {
    #[serde(flatten)]
    session: &'a crate::session_store::RecentSession,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_journal_write: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_session_activity: Option<DateTime<Utc>>,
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
    assigned_to: Option<&str>,
    json: bool,
) -> Result<i32> {
    let unowned_limit = limit.unwrap_or(if all { 10 } else { 1 });
    let limit = limit.unwrap_or(10);
    // In default text output, widen the discovery pool before ranking so
    // hiding the invoking session and reserving slots for substantive sessions
    // still have enough candidates to fill `sessions`.
    let fetch_sessions = if !json && !all && sessions > 0 {
        sessions.saturating_mul(6).max(30)
    } else {
        sessions
    };
    // Pure env + exact recorded session_link comparison: zero sqlite3 reads.
    let current_t3_link = crate::host::t3::current_t3_session_link(ctx.session_link.as_deref());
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
                .then(|| {
                    let probe_limit = (!all && !json).then_some(unowned_limit);
                    crate::context::unowned_surface_with_limit(ctx, &states, &forks, probe_limit)
                        .ok()
                })
                .flatten();
            let worktrees = has_git.then(|| {
                crate::worktree_usage::measure(
                    &ctx.cwd,
                    &states,
                    &crate::commands::fork::checkouts(&forks),
                )
            });
            let (sibling_activity, sibling_warnings) =
                collect_sibling_activity(ctx, &states, current_t3_link.as_deref());
            (
                forks,
                unowned,
                worktrees,
                sibling_activity,
                sibling_warnings,
            )
        });
        let inbox_and_reports = match &store {
            Some(store) => collect_inbox_with_reports(ctx, store, Some(&states), assigned_to),
            None => Ok((
                crate::inbox::Inbox::new(
                    assigned_to
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string),
                ),
                BTreeMap::new(),
            )),
        };
        let (forks, unowned, mut worktrees, sibling_activity, sibling_warnings) = surface_handle
            .join()
            .unwrap_or_else(|_| (Vec::new(), None, None, Vec::new(), Vec::new()));
        // The inbox read every open change's worktree in one batch.
        for usage in worktrees.iter_mut().flat_map(|found| &mut found.changes) {
            let recorded = usage
                .owners
                .iter()
                .find_map(|owner| states.get(&owner.change_id)?.worktree.as_deref());
            if let Some((dirty, untracked)) =
                recorded.and_then(|path| crate::gitio::listing::dirt(Path::new(path)))
            {
                usage.dirty_files = Some(dirty);
                usage.untracked_files = Some(untracked);
            }
        }
        // Git can mark an inaccessible checkout prunable, leaving its
        // owner in the unknown inventory rows instead of the status batch.
        for usage in worktrees.iter_mut().flat_map(|found| &mut found.unknown) {
            if gitio::listing::worktree_path(Path::new(&usage.path))
                == gitio::listing::WorktreePath::Unreadable
            {
                usage.reason.insert_str(0, "uncommitted work unread, ");
            }
        }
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
    let displayed_sessions = select_displayed_sessions(&recent_sessions, sessions, all);
    let t3_delegates = if sessions > 0 && !recent_sessions.is_empty() {
        if json {
            crate::host::t3::catchup_delegates(&recent_sessions, &states)
        } else {
            let owned_displayed: Vec<crate::session_store::RecentSession> = displayed_sessions
                .iter()
                .map(|row| (*row).clone())
                .collect();
            crate::host::t3::catchup_delegates(&owned_displayed, &states)
        }
    } else {
        BTreeMap::new()
    };
    let current_thread_t3_advisory = if !json && sessions > 0 && current_t3_link.is_some() {
        crate::host::t3::active_delegates_for_thread_link(ctx.session_link.as_deref(), &states)
    } else {
        None
    };
    let mut active_delegate_changes: BTreeSet<String> = BTreeSet::new();
    for advisory in t3_delegates
        .values()
        .chain(current_thread_t3_advisory.iter())
    {
        for delegate in &advisory.active_delegates {
            if let Some(change_id) = &delegate.matched_change {
                active_delegate_changes.insert(change_id.clone());
            }
        }
    }
    let current_thread_changes: BTreeSet<String> = match current_t3_link.as_deref() {
        Some(link) => states
            .values()
            .filter(|state| state.closure.is_none() && change_matches_exact_link(state, link))
            .map(|state| state.change_id.clone())
            .collect(),
        None => BTreeSet::new(),
    };
    let current_thread_journal_files: BTreeSet<String> =
        match (current_t3_link.as_deref(), &journal) {
            (Some(link), Ok(_)) => journal_files_matching_exact_link(&ctx.cwd, link),
            _ => BTreeSet::new(),
        };
    let t3_checkout_residue = if store.is_some() {
        collect_t3_checkout_residue(&states)
    } else {
        Vec::new()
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
    let disposition = crate::commands::disposition::collect_with_active_delegates(
        &ctx.cwd,
        has_git,
        &states,
        journal
            .as_ref()
            .map(crate::journal::Orientation::open_entries)
            .unwrap_or(&[]),
        &active_delegate_changes,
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
            .map(|row| {
                let differs = match (row.last_journal_write, row.last_activity) {
                    (Some(jw), Some(act)) => jw.timestamp() != act.timestamp(),
                    _ => false,
                };
                CatchupSession {
                    t3_delegates: t3_delegates.get(&(row.harness.clone(), row.session.clone())),
                    last_journal_write: row.last_journal_write,
                    last_session_activity: differs.then_some(row.last_activity).flatten(),
                    session: row,
                }
            })
            .collect();
        let mut ledger_json = has_git.then(|| serde_json::to_value(&inbox)).transpose()?;
        if let Some(ledger) = ledger_json.as_mut() {
            mark_current_thread_in_ledger_json(ledger, &current_thread_changes);
        }
        let mut journal_json = journal
            .as_ref()
            .ok()
            .map(serde_json::to_value)
            .transpose()?;
        if let Some(journal_val) = journal_json.as_mut() {
            mark_current_thread_in_journal_json(journal_val, &current_thread_journal_files);
        }
        let mut payload = serde_json::json!({
            "schema": "arc-catchup/12",
            "git_health": git_health,
            "ledger": ledger_json,
            "journal": journal_json,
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
        if !t3_checkout_residue.is_empty() {
            payload["t3_checkout_residue"] = serde_json::to_value(&t3_checkout_residue)?;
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
    if store.is_some() {
        if let Ok(Some(change_id)) = crate::context::infer_change_in(&states, &ctx.cwd) {
            println!(
                "hint: this worktree holds {change_id}; run `arc catchup {change_id}` for change summary"
            );
        }
    }
    if let Ok(journal) = &journal {
        if !current_thread_journal_files.is_empty() {
            let thread_handoffs: Vec<&crate::journal::ArtifactEntry> = journal
                .open_entries()
                .iter()
                .filter(|entry| {
                    entry.kind.as_deref() == Some("handoff")
                        && current_thread_journal_files.contains(&entry.file)
                })
                .take(3)
                .collect();
            if !thread_handoffs.is_empty() {
                println!("this thread handoff (unconsumed):");
                for entry in thread_handoffs {
                    let heading = entry.heading.as_deref().unwrap_or(entry.topic.as_str());
                    println!("  {}  {heading}", entry.file);
                    println!("    read: arc journal show {}", entry.file);
                }
            }
        }
    }
    let review_queue = store
        .as_ref()
        .map(|store| collect_review_queue(store, &states))
        .transpose()?;
    // Keep the bounded handoff and journal previews ahead of the ledger:
    // even concise overlap summaries accumulate across many open changes.
    println!("recent sessions ({}):", displayed_sessions.len());
    let mut rendered_t3_threads: BTreeSet<&str> = BTreeSet::new();
    for row in &displayed_sessions {
        let id: String = row.session.chars().take(8).collect();
        let activity = row
            .last_activity
            .map(|activity| activity.to_rfc3339())
            .unwrap_or_else(|| "unknown".to_string());
        let mark = if row.current {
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
        if let (Some(jw), Some(act)) = (row.last_journal_write, row.last_activity) {
            if jw.timestamp() != act.timestamp() {
                println!(
                    "    last journal write: {} (session activity: {})",
                    jw.to_rfc3339(),
                    act.to_rfc3339()
                );
            }
        }
        println!("    session: {}", row.session);
        if let Some(advisory) = t3_delegates.get(&(row.harness.clone(), row.session.clone())) {
            if advisory.scope != Some("session") {
                rendered_t3_threads.insert(advisory.thread_id.as_str());
            }
            println!("    {}", advisory.catchup_line());
            for line in advisory.catchup_active_lines() {
                println!("      {line}");
            }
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
                    "    (+{} more: arc catchup --all)",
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
                    println!("    (+{} more: arc catchup --all)", files.len() - shown);
                }
            }
            if all && !open_supersedes && !row.recent_artifacts.is_empty() {
                for file in row.recent_artifacts.iter().rev() {
                    println!("    {}", format_artifact(file));
                }
            }
        }
    }
    if let Some(advisory) = &current_thread_t3_advisory {
        if !rendered_t3_threads.contains(advisory.thread_id.as_str()) {
            println!("  this thread {}", advisory.catchup_line());
            for line in advisory.catchup_active_lines() {
                println!("    {line}");
            }
        }
    }
    render_session_discovery_errors(&session_discovery_errors, all);
    let thread_files =
        (!current_thread_journal_files.is_empty()).then_some(&current_thread_journal_files);
    let render_journal = |preview| match &journal {
        Ok(journal) => journal.render_with_thread(preview, thread_files),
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
        let mut ordered_rows: Vec<&crate::inbox::InboxRow> = rows.iter().collect();
        if !current_thread_changes.is_empty() {
            ordered_rows.sort_by_key(|row| !current_thread_changes.contains(&row.change_id));
        }
        for row in ordered_rows.into_iter().take(limit) {
            let expanded = if row.scope_expanded {
                " [scope-expanded]"
            } else {
                ""
            };
            let current_mark = if current_thread_changes.contains(&row.change_id) {
                " [this thread]"
            } else {
                ""
            };
            println!(
                "  {}  {} → {}{expanded}{current_mark}",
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
            "{} filed items untouched for >14 days: arc journal list --filed --stale 14",
            report.stale_count
        ),
        Err(error) => println!("filed items: unavailable ({error:#})"),
        _ => {}
    }
    for count in &intake {
        println!("{}", count.line());
    }
    render_forks(&forks);
    render_t3_checkout_residue(&t3_checkout_residue, all);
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
        println!("Full branch and worktree lists: arc catchup --all");
    }
    if all {
        render_journal(None);
    }
    render_catchup_unreadable_warnings(&local_warnings, &sibling_warnings, all);
    Ok(0)
}

#[derive(Debug, Clone, Serialize)]
struct ThreadRefInfo {
    input: String,
    thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment_id: Option<String>,
    env_matches_local: bool,
    with_delegates: bool,
    remote_only: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ThreadChangeMatch {
    change_id: String,
    title: String,
    branch: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matched_sessions: Vec<ThreadMatchedSession>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct ThreadMatchedSession {
    harness: String,
    session: String,
    role: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct ThreadJournalMatch {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_ts: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matched_sessions: Vec<ThreadMatchedSession>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct ThreadDeclaredSection {
    changes: Vec<ThreadChangeMatch>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct ThreadRecordedSection {
    changes: Vec<ThreadChangeMatch>,
    artifacts: Vec<ThreadJournalMatch>,
    workbenches: Vec<ThreadJournalMatch>,
    progress_series: Vec<ThreadJournalMatch>,
}

#[derive(Debug, Clone, Serialize)]
struct ThreadInferredSection {
    basis: &'static str,
    authoritative: bool,
    include_delegates: bool,
    queried: bool,
    native_sessions: Vec<ThreadMatchedSession>,
    matched_sessions: Vec<ThreadMatchedSession>,
    changes: Vec<ThreadChangeMatch>,
    artifacts: Vec<ThreadJournalMatch>,
    workbenches: Vec<ThreadJournalMatch>,
    progress_series: Vec<ThreadJournalMatch>,
}

#[derive(Debug, Serialize)]
struct ThreadCatchupOutput {
    schema: &'static str,
    thread: ThreadRefInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    t3_context: Option<crate::host::t3::T3ThreadContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    declared: ThreadDeclaredSection,
    recorded: ThreadRecordedSection,
    inferred: ThreadInferredSection,
}

fn change_status_label(state: &ChangeState) -> &'static str {
    match state.closure.as_ref().map(|c| c.outcome) {
        None => "open",
        Some(crate::model::Closure::Integrated) => "integrated",
        Some(crate::model::Closure::Abandoned) => "abandoned",
        Some(crate::model::Closure::Superseded) => "superseded",
    }
}

fn insert_journal_match(
    map: &mut BTreeMap<String, ThreadJournalMatch>,
    id: String,
    topic: Option<String>,
    title: Option<String>,
    ts: Option<String>,
    session: Option<ThreadMatchedSession>,
) {
    let entry = map.entry(id.clone()).or_insert_with(|| ThreadJournalMatch {
        id,
        topic: topic.clone(),
        title: title.clone(),
        last_ts: ts.clone(),
        matched_sessions: Vec::new(),
    });
    if entry.topic.is_none() {
        entry.topic = topic;
    }
    if entry.title.is_none() {
        entry.title = title;
    }
    if let Some(ts) = ts {
        if entry
            .last_ts
            .as_deref()
            .is_none_or(|prev| ts.as_str() > prev)
        {
            entry.last_ts = Some(ts);
        }
    }
    if let Some(session) = session {
        if !entry.matched_sessions.contains(&session) {
            entry.matched_sessions.push(session);
            entry.matched_sessions.sort();
        }
    }
}

/// Orient on a T3 thread across `declared`, `recorded`, and advisory `inferred`
/// (`basis: "t3-projection"`, `authoritative: false`) membership sources.
///
/// Invalid or missing `--thread` arguments return exit code 2 with a teaching
/// message naming the accepted forms without falling back to the project view.
pub(crate) fn catchup_thread(
    ctx: &Ctx,
    raw_thread: &str,
    with_delegates: bool,
    json: bool,
) -> Result<i32> {
    let target = match crate::host::t3::parse_thread_arg(raw_thread, ctx.session_link.as_deref()) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("error: {message}");
            return Ok(2);
        }
    };

    let (projection, local_env, env_matches_local, remote_only, note) =
        match crate::host::t3::resolve_store_for_thread(&target, with_delegates) {
            crate::host::t3::ThreadStorePlan::Local { store, local_env } => {
                let proj = crate::host::t3::query_thread_projection(
                    &store,
                    &target.thread_id,
                    with_delegates,
                )
                .map_err(|err| anyhow::anyhow!("{err}"))?;
                let trunc_note = proj.truncated.then(|| {
                    "T3 provider session list reached the projection query limit; results may be partial"
                        .to_string()
                });
                (Some(proj), local_env, true, false, trunc_note)
            }
            crate::host::t3::ThreadStorePlan::RemoteExactOnly { local_env } => (
                None,
                local_env,
                false,
                true,
                Some(
                    "remote environment link; local T3 store not queried (exact link equality only)"
                        .to_string(),
                ),
            ),
            crate::host::t3::ThreadStorePlan::NoLocalStoreExactOnly => (
                None,
                None,
                true,
                false,
                Some("no local T3 store found; showing declared and recorded matches only".to_string()),
            ),
            crate::host::t3::ThreadStorePlan::Refuse(message) => bail!("{message}"),
        };

    let mut session_roles: BTreeMap<(String, String), &'static str> = BTreeMap::new();
    if let Some(proj) = &projection {
        for pair in &proj.native_sessions {
            session_roles.insert(pair.clone(), "thread");
        }
        if with_delegates {
            for pair in &proj.delegate_sessions {
                session_roles.entry(pair.clone()).or_insert("delegate");
            }
        }
    }

    let has_git = super::workspace::has_git_repository(&ctx.cwd)?;
    let store = if has_git {
        crate::store::Store::discover_existing_for_reading(&ctx.cwd)?
    } else {
        None
    };

    let mut declared_changes = Vec::new();
    let mut recorded_changes = Vec::new();
    let mut inferred_changes = Vec::new();
    let mut inferred_matched_sessions = BTreeSet::new();

    if let Some(store) = &store {
        let states = store.readable_states_shared()?;
        for state in states.values() {
            let events = match store.load_events(&state.change_id) {
                Ok(events) => events,
                Err(error) => {
                    eprintln!(
                        "warning: change {} events unreadable: {error:#}",
                        state.change_id
                    );
                    Vec::new()
                }
            };

            let mut is_declared = state.patchsets.iter().any(|patchset| {
                patchset.thread.as_ref().is_some_and(|thread| {
                    crate::host::t3::external_thread_matches(
                        thread,
                        &target,
                        local_env.as_deref(),
                        env_matches_local,
                    )
                })
            });
            let mut is_recorded = state.opened_session_link.as_deref().is_some_and(|raw| {
                crate::host::t3::session_link_matches_thread(
                    raw,
                    &target,
                    local_env.as_deref(),
                    env_matches_local,
                )
            });
            let mut change_sessions = BTreeSet::new();

            for event in &events {
                if !is_declared {
                    if let Payload::PatchsetAdded {
                        thread: Some(thread),
                        ..
                    } = &event.payload
                    {
                        if crate::host::t3::external_thread_matches(
                            thread,
                            &target,
                            local_env.as_deref(),
                            env_matches_local,
                        ) {
                            is_declared = true;
                        }
                    }
                }
                if !is_recorded {
                    if let Some(raw) = event.session_link.as_deref() {
                        if crate::host::t3::session_link_matches_thread(
                            raw,
                            &target,
                            local_env.as_deref(),
                            env_matches_local,
                        ) {
                            is_recorded = true;
                        }
                    }
                }
                if !session_roles.is_empty() {
                    if let (Some(harness), Some(session)) =
                        (event.harness.as_deref(), event.session.as_deref())
                    {
                        let key = (harness.to_owned(), session.to_owned());
                        if let Some(&role) = session_roles.get(&key) {
                            let matched = ThreadMatchedSession {
                                harness: key.0,
                                session: key.1,
                                role,
                            };
                            inferred_matched_sessions.insert(matched.clone());
                            change_sessions.insert(matched);
                        }
                    }
                }
            }

            let status = change_status_label(state);
            if is_declared {
                declared_changes.push(ThreadChangeMatch {
                    change_id: state.change_id.clone(),
                    title: state.title.clone(),
                    branch: state.branch.clone(),
                    status,
                    matched_sessions: Vec::new(),
                });
            }
            if is_recorded {
                recorded_changes.push(ThreadChangeMatch {
                    change_id: state.change_id.clone(),
                    title: state.title.clone(),
                    branch: state.branch.clone(),
                    status,
                    matched_sessions: Vec::new(),
                });
            }
            if !change_sessions.is_empty() {
                inferred_changes.push(ThreadChangeMatch {
                    change_id: state.change_id.clone(),
                    title: state.title.clone(),
                    branch: state.branch.clone(),
                    status,
                    matched_sessions: change_sessions.into_iter().collect(),
                });
            }
        }
    }

    let mut recorded_artifacts = BTreeMap::new();
    let mut recorded_workbenches = BTreeMap::new();
    let mut recorded_series = BTreeMap::new();
    let mut inferred_artifacts = BTreeMap::new();
    let mut inferred_workbenches = BTreeMap::new();
    let mut inferred_series = BTreeMap::new();

    if let Ok(dir) = crate::journal::resolve_dir(&ctx.cwd) {
        if let Ok(events) = crate::journal::read_events(&dir) {
            for event in &events {
                let Ok(value) = serde_json::to_value(event) else {
                    continue;
                };
                let (kind, id) = if let Some(file) = event.file.as_deref() {
                    if file.ends_with("-progress.md") {
                        ("series", file.to_owned())
                    } else {
                        ("artifact", file.to_owned())
                    }
                } else if let Some(wb) = value["workbench"].as_str().filter(|s| !s.is_empty()) {
                    ("workbench", wb.to_owned())
                } else {
                    continue;
                };
                let topic = value["topic"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                let title = value["title"]
                    .as_str()
                    .or_else(|| value["purpose"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                let ts = value["ts"].as_str().map(str::to_owned);

                if value["session_link"].as_str().is_some_and(|raw| {
                    crate::host::t3::session_link_matches_thread(
                        raw,
                        &target,
                        local_env.as_deref(),
                        env_matches_local,
                    )
                }) {
                    let dest = match kind {
                        "series" => &mut recorded_series,
                        "workbench" => &mut recorded_workbenches,
                        _ => &mut recorded_artifacts,
                    };
                    insert_journal_match(
                        dest,
                        id.clone(),
                        topic.clone(),
                        title.clone(),
                        ts.clone(),
                        None,
                    );
                }

                if !session_roles.is_empty() {
                    if let (Some(harness), Some(session)) = (event.harness(), event.session()) {
                        let key = (harness.to_owned(), session.to_owned());
                        if let Some(&role) = session_roles.get(&key) {
                            let matched = ThreadMatchedSession {
                                harness: key.0,
                                session: key.1,
                                role,
                            };
                            inferred_matched_sessions.insert(matched.clone());
                            let dest = match kind {
                                "series" => &mut inferred_series,
                                "workbench" => &mut inferred_workbenches,
                                _ => &mut inferred_artifacts,
                            };
                            insert_journal_match(dest, id, topic, title, ts, Some(matched));
                        }
                    }
                }
            }
        }
    }

    let projected_native_sessions: Vec<ThreadMatchedSession> = session_roles
        .iter()
        .map(|((harness, session), &role)| ThreadMatchedSession {
            harness: harness.clone(),
            session: session.clone(),
            role,
        })
        .collect();

    let output = ThreadCatchupOutput {
        schema: "arc-catchup-thread/1",
        thread: ThreadRefInfo {
            input: target.raw,
            thread_id: target.thread_id,
            environment_id: target.environment_id,
            env_matches_local,
            with_delegates,
            remote_only,
        },
        t3_context: projection.as_ref().map(|proj| proj.context.clone()),
        note,
        declared: ThreadDeclaredSection {
            changes: declared_changes,
        },
        recorded: ThreadRecordedSection {
            changes: recorded_changes,
            artifacts: recorded_artifacts.into_values().collect(),
            workbenches: recorded_workbenches.into_values().collect(),
            progress_series: recorded_series.into_values().collect(),
        },
        inferred: ThreadInferredSection {
            basis: "t3-projection",
            authoritative: false,
            include_delegates: with_delegates,
            queried: projection.is_some(),
            native_sessions: projected_native_sessions,
            matched_sessions: inferred_matched_sessions.into_iter().collect(),
            changes: inferred_changes,
            artifacts: inferred_artifacts.into_values().collect(),
            workbenches: inferred_workbenches.into_values().collect(),
            progress_series: inferred_series.into_values().collect(),
        },
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        render_catchup_thread(&output);
    }
    Ok(0)
}

fn format_catchup_thread(output: &ThreadCatchupOutput) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "thread: {}", output.thread.input);
    if let Some(note) = &output.note {
        let _ = writeln!(out, "note: {note}");
    }
    if let Some(ctx) = &output.t3_context {
        let _ = writeln!(out, "t3 context (advisory, {}):", ctx.basis);
        for line in ctx.render_lines() {
            let _ = writeln!(out, "  {line}");
        }
    }

    let _ = writeln!(out, "declared ({}):", output.declared.changes.len());
    if output.declared.changes.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for ch in &output.declared.changes {
            let _ = writeln!(
                out,
                "  change {} [{}] {} ({})",
                ch.change_id, ch.status, ch.title, ch.branch
            );
        }
    }

    let recorded_total = output.recorded.changes.len()
        + output.recorded.artifacts.len()
        + output.recorded.workbenches.len()
        + output.recorded.progress_series.len();
    let _ = writeln!(out, "recorded ({recorded_total}):");
    if recorded_total == 0 {
        let _ = writeln!(out, "  (none)");
    } else {
        let (repeated, own): (Vec<_>, Vec<_>) = output.recorded.changes.iter().partition(|ch| {
            let declared = &output.declared.changes;
            declared.iter().any(|other| other.change_id == ch.change_id)
        });
        if !repeated.is_empty() {
            let _ = writeln!(
                out,
                "  {} change(s) listed above also recorded this thread",
                repeated.len()
            );
        }
        for ch in own {
            let _ = writeln!(
                out,
                "  change {} [{}] {} ({})",
                ch.change_id, ch.status, ch.title, ch.branch
            );
        }
        for item in &output.recorded.artifacts {
            let title = item.title.as_deref().unwrap_or("");
            let _ = writeln!(out, "  artifact {}  {title}", item.id);
        }
        for item in &output.recorded.workbenches {
            let title = item.title.as_deref().unwrap_or("");
            let _ = writeln!(out, "  workbench {}  {title}", item.id);
        }
        for item in &output.recorded.progress_series {
            let title = item.title.as_deref().unwrap_or("");
            let _ = writeln!(out, "  series {}  {title}", item.id);
        }
    }

    let inferred_total = output.inferred.changes.len()
        + output.inferred.artifacts.len()
        + output.inferred.workbenches.len()
        + output.inferred.progress_series.len();
    let _ = writeln!(
        out,
        "inferred ({inferred_total}, advisory, {}, authoritative: false):",
        output.inferred.basis
    );
    if !output.inferred.queried {
        let _ = writeln!(out, "  (not queried)");
    } else if inferred_total == 0 {
        if output.inferred.native_sessions.is_empty() {
            let _ = writeln!(
                out,
                "  (none; no T3 native sessions projected for this thread)"
            );
        } else {
            let projected = output
                .inferred
                .native_sessions
                .iter()
                .map(|s| format!("{}:{} ({})", s.harness, s.session, s.role))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "  (no Arc ledger or journal writes recorded for projected session(s): {projected})"
            );
        }
    } else {
        let shown = |id: &str| {
            output
                .declared
                .changes
                .iter()
                .chain(&output.recorded.changes)
                .any(|change| change.change_id == id)
                || output
                    .recorded
                    .artifacts
                    .iter()
                    .chain(&output.recorded.workbenches)
                    .chain(&output.recorded.progress_series)
                    .any(|item| item.id == id)
        };
        let repeated = output
            .inferred
            .changes
            .iter()
            .map(|change| change.change_id.as_str())
            .chain(
                output
                    .inferred
                    .artifacts
                    .iter()
                    .chain(&output.inferred.workbenches)
                    .chain(&output.inferred.progress_series)
                    .map(|item| item.id.as_str()),
            )
            .filter(|id| shown(id))
            .count();
        if repeated > 0 {
            let _ = writeln!(
                out,
                "  {repeated} item(s) listed above also match a projected session"
            );
        }
        for ch in &output.inferred.changes {
            if shown(&ch.change_id) {
                continue;
            }
            let via = ch
                .matched_sessions
                .iter()
                .map(|s| format!("{}/{} ({})", s.harness, s.session, s.role))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "  change {} [{}] {} ({}) via {via}",
                ch.change_id, ch.status, ch.title, ch.branch
            );
        }
        for item in &output.inferred.artifacts {
            if shown(&item.id) {
                continue;
            }
            let title = item.title.as_deref().unwrap_or("");
            let via = item
                .matched_sessions
                .iter()
                .map(|s| format!("{}/{} ({})", s.harness, s.session, s.role))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "  artifact {}  {title} via {via}", item.id);
        }
        for item in &output.inferred.workbenches {
            if shown(&item.id) {
                continue;
            }
            let title = item.title.as_deref().unwrap_or("");
            let via = item
                .matched_sessions
                .iter()
                .map(|s| format!("{}/{} ({})", s.harness, s.session, s.role))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "  workbench {}  {title} via {via}", item.id);
        }
        for item in &output.inferred.progress_series {
            if shown(&item.id) {
                continue;
            }
            let title = item.title.as_deref().unwrap_or("");
            let via = item
                .matched_sessions
                .iter()
                .map(|s| format!("{}/{} ({})", s.harness, s.session, s.role))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "  series {}  {title} via {via}", item.id);
        }
        let unmatched: Vec<String> = output
            .inferred
            .native_sessions
            .iter()
            .filter(|s| !output.inferred.matched_sessions.contains(s))
            .map(|s| format!("{}:{} ({})", s.harness, s.session, s.role))
            .collect();
        if !unmatched.is_empty() {
            let _ = writeln!(
                out,
                "  projected session(s) with no Arc ledger or journal writes: {}",
                unmatched.join(", ")
            );
        }
    }
    out
}

fn render_catchup_thread(output: &ThreadCatchupOutput) {
    print!("{}", format_catchup_thread(output));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::RecentSession;

    #[test]
    fn session_discovery_errors_deduplicate_identical_scan_bounds() {
        let errors = vec![
            "antigravity: incomplete session coverage after 48 candidates; ranking may omit sessions outside the backend scan bound".to_string(),
            "antigravity: incomplete session coverage after 48 candidates; ranking may omit sessions outside the backend scan bound".to_string(),
            "codex: incomplete session coverage after 12 candidates; ranking may omit sessions outside the backend scan bound".to_string(),
        ];
        let compact = format_session_discovery_errors(&errors, false);
        assert_eq!(compact.len(), 1);
        assert_eq!(
            compact[0],
            "  sessions: scan bound reached (antigravity: 48, codex: 12); ranking may omit older sessions"
        );
        let expanded = format_session_discovery_errors(&errors, true);
        assert_eq!(expanded.len(), 2);
    }

    #[test]
    fn select_displayed_sessions_hides_invoking_and_reserves_substantive_slots() {
        let mut invoking = RecentSession::new("antigravity", "invoking-lead");
        invoking.current = true;
        invoking.journal_items = 1;
        invoking.has_recorded_activity = true;

        let mut rows = vec![invoking];
        for i in 0..4 {
            let sub = RecentSession::new("antigravity", &format!("subagent-{i}"));
            rows.push(sub);
        }
        for i in 0..5 {
            let mut lead = RecentSession::new("codex", &format!("prior-lead-{i}"));
            lead.journal_items = 2;
            lead.has_recorded_activity = true;
            rows.push(lead);
        }

        let displayed = select_displayed_sessions(&rows, 5, false);
        assert_eq!(displayed.len(), 5);
        assert!(displayed.iter().all(|r| !r.current));
        let substantive: Vec<&str> = displayed
            .iter()
            .filter(|r| is_substantive_session(r))
            .map(|r| r.session.as_str())
            .collect();
        assert_eq!(
            substantive,
            vec![
                "prior-lead-0",
                "prior-lead-1",
                "prior-lead-2",
                "prior-lead-3"
            ]
        );

        let expanded = select_displayed_sessions(&rows, 5, true);
        assert_eq!(expanded[0].session, "invoking-lead");
    }

    #[test]
    fn select_displayed_sessions_single_session_fallback_vs_multi_session_hiding() {
        let mut substantive_invoking = RecentSession::new("antigravity", "solo-lead");
        substantive_invoking.current = true;
        substantive_invoking.journal_items = 1;
        substantive_invoking.handoffs = vec!["20261225T000000Z-resume-handoff.md".to_string()];

        let solo = select_displayed_sessions(std::slice::from_ref(&substantive_invoking), 5, false);
        assert_eq!(solo.len(), 1);
        assert_eq!(solo[0].session, "solo-lead");

        let mut brand_new_invoking = RecentSession::new("antigravity", "fresh-lead");
        brand_new_invoking.current = true;
        let fresh_rows = [brand_new_invoking];
        let fresh = select_displayed_sessions(&fresh_rows, 5, false);
        assert!(fresh.is_empty());

        let other = RecentSession::new("codex", "other-session");
        let multi_rows = [substantive_invoking, other];
        let multi = select_displayed_sessions(&multi_rows, 5, false);
        assert_eq!(multi.len(), 1);
        assert_eq!(multi[0].session, "other-session");
    }

    #[test]
    fn sibling_activity_sorts_current_thread_siblings_ahead_of_larger_non_thread_siblings() {
        let mut rows = vec![
            SiblingActivityRow {
                project: "busy-other".to_string(),
                anchor: "/code/busy-other".to_string(),
                open_changes: 9,
                thread_open_changes: 0,
                thread_handoffs: Vec::new(),
            },
            SiblingActivityRow {
                project: "rotulus".to_string(),
                anchor: "/code/rotulus".to_string(),
                open_changes: 1,
                thread_open_changes: 1,
                thread_handoffs: vec!["20261225T000000Z-sync-handoff.md".to_string()],
            },
            SiblingActivityRow {
                project: "handoff-only".to_string(),
                anchor: "/code/handoff-only".to_string(),
                open_changes: 0,
                thread_open_changes: 0,
                thread_handoffs: vec!["20261225T000000Z-note-handoff.md".to_string()],
            },
        ];
        sort_sibling_activity_rows(&mut rows);
        let order: Vec<&str> = rows.iter().map(|r| r.project.as_str()).collect();
        assert_eq!(order, vec!["rotulus", "handoff-only", "busy-other"]);
    }

    #[test]
    fn format_catchup_thread_distinguishes_projected_native_sessions_without_arc_writes() {
        let output = ThreadCatchupOutput {
            schema: "arc-catchup-thread/1",
            thread: ThreadRefInfo {
                input: "t3-thread://v2/env-1/delegate-t".to_string(),
                thread_id: "delegate-t".to_string(),
                environment_id: Some("env-1".to_string()),
                env_matches_local: true,
                with_delegates: false,
                remote_only: false,
            },
            t3_context: Some(crate::host::t3::T3ThreadContext {
                basis: "t3-projection",
                authoritative: false,
                thread_id: "delegate-t".to_string(),
                environment_id: Some("env-1".to_string()),
                link: "t3-thread://v2/env-1/delegate-t".to_string(),
                title: Some("Clearing Delegate".to_string()),
                branch: None,
                worktree_path: None,
                delegate_counts: None,
                native_sessions: vec![crate::host::t3::T3NativeSession {
                    harness: "claude".to_string(),
                    session: "ae74cc12-04b8-4eae-8024-66843a24e2c9".to_string(),
                    role: "thread",
                }],
                drill_down_command: "tapes exchange --delegates t3-thread://v2/env-1/delegate-t"
                    .to_string(),
            }),
            note: None,
            declared: ThreadDeclaredSection::default(),
            recorded: ThreadRecordedSection::default(),
            inferred: ThreadInferredSection {
                basis: "t3-projection",
                authoritative: false,
                include_delegates: false,
                queried: true,
                native_sessions: vec![ThreadMatchedSession {
                    harness: "claude".to_string(),
                    session: "ae74cc12-04b8-4eae-8024-66843a24e2c9".to_string(),
                    role: "thread",
                }],
                matched_sessions: Vec::new(),
                changes: Vec::new(),
                artifacts: Vec::new(),
                workbenches: Vec::new(),
                progress_series: Vec::new(),
            },
        };

        let text = format_catchup_thread(&output);
        assert!(
            text.contains(
                "Native sessions (projected, advisory): claude:ae74cc12-04b8-4eae-8024-66843a24e2c9 (thread)"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "no Arc ledger or journal writes recorded for projected session(s): claude:ae74cc12-04b8-4eae-8024-66843a24e2c9 (thread)"
            ),
            "{text}"
        );
        assert!(!text.contains('\u{2014}') && !text.contains('\u{00b7}'));

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["t3_context"]["authoritative"], false);
        assert_eq!(
            json["t3_context"]["native_sessions"],
            serde_json::json!([{
                "harness": "claude",
                "session": "ae74cc12-04b8-4eae-8024-66843a24e2c9",
                "role": "thread",
            }])
        );
        assert_eq!(json["inferred"]["authoritative"], false);
        assert_eq!(json["inferred"]["queried"], true);
        assert_eq!(
            json["inferred"]["native_sessions"],
            json["t3_context"]["native_sessions"]
        );
        assert_eq!(json["inferred"]["matched_sessions"], serde_json::json!([]));
    }
}
