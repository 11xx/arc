//! Repository integration policy from project and operator declarations.
//!
//! `.arc/policy.toml` travels with a repository. The operator policy is kept
//! beside the repository ledger under Git's common directory, so a clone can
//! carry local review policy without adding it to the contributed tree.

use crate::config::{GitIdentityMode, ProvenanceBehavior};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A dated election retained on a read that uses its model-match exception.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TiebreakReviewer {
    pub model: String,
    pub since: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<chrono::DateTime<chrono::Utc>>,
}

impl TiebreakReviewer {
    pub(crate) fn validate(&self) -> Result<()> {
        if crate::coordinate::model_defect(&self.model, None).is_some()
            || crate::model::model_effort(&self.model).is_none()
            || self.model.contains(':')
            || self.model.matches('#').count() != 1
            || self.model.chars().any(char::is_whitespace)
            || self.model.trim() != self.model
        {
            anyhow::bail!("model must be a model#effort coordinate with effort");
        }
        if self.until.is_some_and(|until| until <= self.since) {
            anyhow::bail!("until must be after since (exclusive end)");
        }
        Ok(())
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.model.split('#').next() == other.model.split('#').next()
            && self.until.is_none_or(|until| other.since < until)
            && other.until.is_none_or(|until| self.since < until)
    }

    pub fn label(&self) -> String {
        format!(
            "tie-break reviewer {} (policy since {})",
            self.model,
            self.since.to_rfc3339()
        )
    }
}

fn append_tiebreak_reviewers(
    entries: &mut Vec<TiebreakReviewer>,
    raw: Vec<toml::Value>,
    source: &str,
) -> Result<()> {
    for (index, value) in raw.into_iter().enumerate() {
        let name = format!("{source} policy.tiebreak_reviewers[{index}]");
        let entry: TiebreakReviewer = value
            .try_into()
            .with_context(|| format!("invalid {name}"))?;
        entry
            .validate()
            .with_context(|| format!("invalid {name}: {:?}", entry.model))?;
        if let Some(previous) = entries.iter().find(|previous| entry.overlaps(previous)) {
            anyhow::bail!(
                "invalid {name}: {:?} overlaps tiebreak_reviewers entry since {}",
                entry.model,
                previous.since
            );
        }
        entries.push(entry);
    }
    Ok(())
}

/// Effective policy declarations and the source files that supplied them.
#[derive(Debug, Default)]
pub struct PolicyFile {
    pub replica: crate::import_authorization::ReplicaPolicy,
    pub policy: Policy,
    pub review: Review,
    pub provenance: ProvenanceBehavior,
    pub danger: Danger,
    /// Declared when the repository receives contributions rather than
    /// merges: its history shape is the receiver's, and `integrate` records a
    /// change as ready to send instead of merging it.
    pub contribution: Option<Contribution>,
    pub integration_history: History,
    pub candidates: Candidates,
    pub trailers: Trailers,
    pub sources: PolicySources,
    /// Parsed project and operator style inputs from this policy reading.
    pub(crate) style_layers: Vec<(String, toml::Value, bool)>,
}

/// Contribution trailer behavior at integration time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trailers {
    /// Automatically stamp missing projected contribution trailers during
    /// `arc land` and `arc land --together`. Defaults to `true`.
    pub auto: bool,
}

impl Default for Trailers {
    fn default() -> Self {
        Self { auto: true }
    }
}

/// How candidate selection treats evidence recorded on another registration.
#[derive(Debug, Default)]
pub struct Candidates {
    /// No default: selection requires the project to have declared one.
    pub evaluation_reuse: Option<EvaluationReuse>,
}

/// Whether evaluation evidence recorded on one registration counts for
/// another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvaluationReuse {
    /// Evidence counts where tree, declaration, and recorded environment are
    /// equal; an unrecorded environment matches nothing.
    MatchingCoordinates,
    /// Every registration is evaluated on its own.
    Never,
}

impl EvaluationReuse {
    pub fn as_str(self) -> &'static str {
        match self {
            EvaluationReuse::MatchingCoordinates => "matching-coordinates",
            EvaluationReuse::Never => "never",
        }
    }
}

/// How a contributed change's history must look when it is sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum History {
    /// Every commit of the change is sent as it stands.
    #[default]
    Preserve,
    /// The change is sent as one commit on its base.
    Squash,
}

impl History {
    pub fn as_str(self) -> &'static str {
        match self {
            History::Preserve => "preserve",
            History::Squash => "squash",
        }
    }
}

/// A repository whose integration happens at a receiver arc cannot see.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Contribution {
    pub history: History,
}

/// Stable origin labels for every policy declaration.
#[derive(Debug, Default)]
pub struct PolicySources {
    entries: BTreeMap<String, BTreeSet<String>>,
}

impl PolicySources {
    fn record(&mut self, rule: String, source: &str) {
        self.entries
            .entry(rule)
            .or_default()
            .insert(source.to_string());
    }

    pub fn as_map(&self) -> BTreeMap<String, Vec<String>> {
        self.entries
            .iter()
            .map(|(rule, sources)| (rule.clone(), sources.iter().cloned().collect()))
            .collect()
    }

    pub fn sources_for(&self, rule: &str) -> Vec<String> {
        self.entries
            .get(rule)
            .map(|sources| sources.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Surfaces the project or operator has declared dangerous. Under
/// `forbid_self_approval`, a change touching one needs a verdict from
/// somebody other than its author; elsewhere authorship refuses no approval.
///
/// The declaration is a judgement made once, in a reviewable commit or local
/// operator policy, by an identifiable author — rather than one made per
/// change by the party under pressure to ship.
#[derive(Debug, Default)]
pub struct Danger {
    /// Path globs. `*` matches within a path segment, `**` across segments.
    pub paths: Vec<String>,
    /// Files deliberately classified as not dangerous. An entry is a claim
    /// somebody made and a reviewer accepted, not an absence of one.
    pub acknowledged_safe: Vec<String>,
    /// Directory prefixes inside which classification is closed: every tracked
    /// file must match `paths` or `acknowledged_safe`, and `arc doctor` fails
    /// on one that matches neither.
    ///
    /// Without a declared root the list is open-world, which fails in the
    /// permissive direction: a file nobody classified matches nothing, looks
    /// safe, and lands on a self-verdict. Declaring the root turns adding or
    /// renaming a file from a silent escalation into a loud one.
    pub source_roots: Vec<String>,
}

/// A tracked path inside a declared source root needs exactly one classification.
#[derive(PartialEq, Eq)]
pub(crate) enum ClassificationProblem {
    Unclassified,
    Conflict,
}

fn under_source_root(root: &str, path: &[u8]) -> bool {
    let root = root.as_bytes();
    if root.is_empty() {
        return false;
    }
    if root.ends_with(b"/") {
        path.starts_with(root)
    } else {
        path == root || (path.starts_with(root) && path.get(root.len()) == Some(&b'/'))
    }
}

impl Danger {
    pub(crate) fn classification_problem(&self, path: &[u8]) -> Option<ClassificationProblem> {
        if !self
            .source_roots
            .iter()
            .any(|root| under_source_root(root, path))
        {
            return None;
        }
        let safe = self
            .acknowledged_safe
            .iter()
            .any(|pattern| glob_match_bytes(pattern, path));
        match (self.is_dangerous_bytes(path), safe) {
            (false, false) => Some(ClassificationProblem::Unclassified),
            (true, true) => Some(ClassificationProblem::Conflict),
            _ => None,
        }
    }

    /// Whether a path is declared dangerous.
    pub fn is_dangerous(&self, path: &str) -> bool {
        self.paths.iter().any(|pattern| glob_match(pattern, path))
    }

    /// Whether a raw Git path matches any declared dangerous pattern.
    pub fn is_dangerous_bytes(&self, path: &[u8]) -> bool {
        self.paths
            .iter()
            .any(|pattern| glob_match_bytes(pattern, path))
    }

    /// Declared patterns every one of `changed` is checked against, returning
    /// the paths that matched. Empty means the change touched nothing the
    /// project called dangerous.
    pub fn matching<'a>(&self, changed: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut hits: Vec<String> = changed
            .into_iter()
            .filter(|path| self.paths.iter().any(|pattern| glob_match(pattern, path)))
            .map(str::to_string)
            .collect();
        hits.sort();
        hits.dedup();
        hits
    }

    /// Raw Git paths matched against declared dangerous patterns, sorted and
    /// deduplicated as lossy UTF-8 strings.
    pub fn matching_bytes<'a>(&self, changed: impl IntoIterator<Item = &'a [u8]>) -> Vec<String> {
        let mut hits: Vec<String> = changed
            .into_iter()
            .filter(|path| self.is_dangerous_bytes(path))
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        hits.sort();
        hits.dedup();
        hits
    }

    pub fn is_declared(&self) -> bool {
        !self.paths.is_empty()
    }
}

/// Minimal path glob: `**` spans separators, `*` stops at one, everything
/// else is literal. A trailing `/` matches everything beneath a directory.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    glob_match_bytes(pattern, path.as_bytes())
}

pub(crate) fn glob_match_bytes(pattern: &str, path: &[u8]) -> bool {
    // A trailing `/` names a subtree, which is `/**` — spelled out rather than
    // matched by prefix so wildcards keep working ahead of it.
    if let Some(prefix) = pattern.strip_suffix('/') {
        return matches_from(format!("{prefix}/**").as_bytes(), path);
    }
    matches_from(pattern.as_bytes(), path)
}

fn matches_from(pattern: &[u8], path: &[u8]) -> bool {
    enum Token {
        Literal(u8),
        Star,
        DoubleStar,
        DoubleStarSlash,
    }

    let mut tokens = Vec::with_capacity(pattern.len());
    let mut index = 0;
    while index < pattern.len() {
        if pattern[index] == b'*' && pattern.get(index + 1) == Some(&b'*') {
            if pattern.get(index + 2) == Some(&b'/') {
                // `**/` also matches zero directories, so `src/**/*.rs` covers
                // `src/mod.rs`. Without this a pattern silently misses direct
                // children, and a miss here lowers a gate rather than raising it.
                tokens.push(Token::DoubleStarSlash);
                index += 3;
            } else {
                tokens.push(Token::DoubleStar);
                index += 2;
            }
        } else if pattern[index] == b'*' {
            tokens.push(Token::Star);
            index += 1;
        } else {
            tokens.push(Token::Literal(pattern[index]));
            index += 1;
        }
    }

    let n = path.len();
    let mut dp = vec![false; n + 1];
    let mut next = vec![false; n + 1];
    dp[0] = true;

    for token in tokens {
        next.fill(false);
        match token {
            Token::Literal(byte) => {
                for (j, &p) in path.iter().enumerate() {
                    if dp[j] && p == byte {
                        next[j + 1] = true;
                    }
                }
            }
            Token::Star => {
                let mut active = false;
                for (j, (&matched, out)) in dp.iter().zip(next.iter_mut()).enumerate() {
                    if matched {
                        active = true;
                    }
                    if active {
                        *out = true;
                    }
                    if path.get(j) == Some(&b'/') {
                        active = false;
                    }
                }
            }
            Token::DoubleStar => {
                let mut active = false;
                for (&matched, out) in dp.iter().zip(next.iter_mut()) {
                    if matched {
                        active = true;
                    }
                    if active {
                        *out = true;
                    }
                }
            }
            Token::DoubleStarSlash => {
                let mut active = false;
                for (j, &matched) in dp.iter().enumerate() {
                    if matched {
                        next[j] = true;
                        active = true;
                    }
                    if active && path.get(j) == Some(&b'/') {
                        next[j + 1] = true;
                    }
                }
            }
        }
        std::mem::swap(&mut dp, &mut next);
    }

    dp[n]
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyLayer {
    replica: Option<crate::import_authorization::ReplicaPolicy>,
    defaults: Option<toml::Value>,
    integration: Option<IntegrationLayer>,
    policy: Option<PolicyLayerPolicy>,
    review: Option<ReviewLayer>,
    provenance: Option<ProvenanceLayer>,
    danger: Option<DangerLayer>,
    contribution: Option<ContributionLayer>,
    candidates: Option<CandidatesLayer>,
    trailers: Option<TrailersLayer>,
    #[allow(dead_code)]
    git: Option<GitLayer>,
    // Operator policy also carries gate tables validated by `gates::parse_operator_text`.
    #[allow(dead_code)]
    confine: Option<toml::Value>,
    #[allow(dead_code)]
    selection: Option<toml::Value>,
    #[allow(dead_code)]
    budget: Option<toml::Value>,
    #[allow(dead_code)]
    probes: Option<toml::Value>,
    #[allow(dead_code)]
    gates: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitLayer {
    #[allow(dead_code)]
    allow_local_identity: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrailersLayer {
    auto: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct IntegrationLayer {
    shapes: Option<Vec<String>>,
    history: Option<History>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidatesLayer {
    evaluation_reuse: Option<EvaluationReuse>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContributionLayer {
    history: Option<History>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyLayerPolicy {
    forbid_self_approval: Option<bool>,
    review_clearance: Option<DeclaredClearance>,
    review_clearance_since: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    tiebreak_reviewers: Vec<toml::Value>,
    require_declared_actor: Option<bool>,
    debt_count_threshold: Option<usize>,
    debt_age_threshold_seconds: Option<u64>,
    worktree_free_floor_bytes: Option<u64>,
    scope_growth_advisory_factor: Option<f64>,
    scope_growth_advisory_lines: Option<u64>,
    scope_new_files_advisory: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewLayer {
    rounds: Option<std::num::NonZeroU32>,
    final_round_max_lines: Option<std::num::NonZeroU64>,
    checklist: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvenanceLayer {
    git_identity: Option<GitIdentityMode>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DangerLayer {
    paths: Option<Vec<String>>,
    acknowledged_safe: Option<Vec<String>>,
    source_roots: Option<Vec<String>>,
}

/// Operator policy is stored in the repository's shared Git directory, next
/// to the ledger, so linked worktrees and clones resolve one local file.
pub fn operator_path(repo_toplevel: &Path) -> Result<PathBuf> {
    Ok(crate::gitio::common_dir(repo_toplevel)?.join("arc/operator-policy.toml"))
}

const PROJECT_SOURCE: &str = ".arc/policy.toml";
const OPERATOR_SOURCE: &str = "<git-common-dir>/arc/operator-policy.toml";

/// Validate the policy portion of an operator-policy document.
pub fn validate_operator_text(text: &str) -> Result<()> {
    crate::style::validate_policy(text, "operator policy")?;
    let layer = toml::from_str::<PolicyLayer>(text).context("malformed operator policy TOML")?;
    if let Some(replica) = layer.replica {
        replica.validate()?;
    }
    if let Some(policy) = layer.policy {
        append_tiebreak_reviewers(
            &mut Vec::new(),
            policy.tiebreak_reviewers,
            "operator policy",
        )?;
        if let Some(factor) = policy.scope_growth_advisory_factor {
            validate_scope_growth_advisory_factor(factor, "operator policy")?;
        }
    }
    Ok(())
}

fn validate_scope_growth_advisory_factor(value: f64, origin: &str) -> Result<()> {
    if !value.is_finite() || value <= 1.0 {
        anyhow::bail!(
            "{origin}: policy.scope_growth_advisory_factor must be a finite number greater than 1.0 (got {value})"
        );
    }
    Ok(())
}

/// Read dangerous patterns without interpreting unrelated append-policy rules.
pub fn danger_paths(cwd: &Path, revision: Option<&str>) -> Result<Vec<String>> {
    #[derive(Default, Deserialize)]
    struct Paths {
        #[serde(default)]
        paths: Vec<String>,
    }
    #[derive(Deserialize)]
    struct CoveragePolicy {
        #[serde(default)]
        danger: Paths,
    }
    let project = match revision {
        Some(revision) => crate::gitio::file_at(cwd, revision, PROJECT_SOURCE)?,
        None => read_optional(&cwd.join(PROJECT_SOURCE))?,
    };
    let operator = read_optional(&operator_path(cwd)?)?;
    let mut paths = BTreeSet::new();
    for text in [project, operator].into_iter().flatten() {
        let layer: CoveragePolicy =
            toml::from_str(&text).context("malformed danger declarations")?;
        paths.extend(layer.danger.paths);
    }
    Ok(paths.into_iter().collect())
}

/// Load the policy in force in the checkout at `repo_toplevel`.
pub fn load(repo_toplevel: &Path) -> Result<PolicyFile> {
    load_with_operator_path(repo_toplevel, &operator_path(repo_toplevel)?)
}

/// Read checkout and operator policy through already resolved paths, without Git.
pub(crate) fn load_with_operator_path(repo_toplevel: &Path, operator: &Path) -> Result<PolicyFile> {
    let path = repo_toplevel.join(PROJECT_SOURCE);
    let project = read_optional(&path)?.map(|text| (path.display().to_string(), text));
    layered_with_operator(operator, project)
}

/// Load the policy with the project layer read from the tree committed at
/// `revision`, wherever `cwd` stands in the repository.
pub fn load_at(cwd: &Path, revision: &str) -> Result<PolicyFile> {
    let project = crate::gitio::file_at(cwd, revision, PROJECT_SOURCE)?
        .map(|text| (format!("{PROJECT_SOURCE} at {revision}"), text));
    layered(cwd, project)
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Layer the project declaration, given as its origin and text, under the
/// operator's. `repo` is any path inside the repository.
fn layered(repo: &Path, project: Option<(String, String)>) -> Result<PolicyFile> {
    let operator = operator_path(repo)?;
    layered_with_operator(&operator, project)
}

fn layered_with_operator(operator: &Path, project: Option<(String, String)>) -> Result<PolicyFile> {
    let operator = read_optional(operator)?.map(|text| (operator.display().to_string(), text));
    let mut layers = Vec::new();
    let mut style_layers = Vec::new();
    for (source, layer) in [(PROJECT_SOURCE, project), (OPERATOR_SOURCE, operator)] {
        let Some((origin, text)) = layer else {
            continue;
        };
        let style = crate::style::parse(&text, &origin, false)?;
        style_layers.push((format!("{source}:{origin}"), style, false));
        let layer =
            toml::from_str::<PolicyLayer>(&text).with_context(|| format!("malformed {origin}"))?;
        if let Some(replica) = &layer.replica {
            if source == PROJECT_SOURCE
                && toml::from_str::<toml::Value>(&text)?["replica"]
                    .as_table()
                    .is_some_and(|table| {
                        table
                            .keys()
                            .any(|key| key != "provisional_enabled" && key != "protected_targets")
                    })
            {
                anyhow::bail!("{origin}: replica enrollment and review trust are operator-only");
            }
            replica
                .validate()
                .with_context(|| format!("invalid {origin}: replica"))?;
        }
        layers.push((source.to_string(), layer));
    }

    let mut replica = crate::import_authorization::ReplicaPolicy::default();
    let mut policy = Policy::default();
    let mut review = Review::default();
    let mut danger = Danger::default();
    let mut sources = PolicySources::default();
    let mut provenance_modes = Vec::new();
    let mut debt_count_threshold = Vec::new();
    let mut debt_age_threshold_seconds = Vec::new();
    let mut worktree_free_floor_bytes = Vec::new();
    let mut scope_growth_advisory_factor = Vec::new();
    let mut scope_growth_advisory_lines = Vec::new();
    let mut scope_new_files_advisory = Vec::new();
    let mut checklist = Vec::new();
    let mut checklist_seen = BTreeSet::new();
    let mut paths = Vec::new();
    let mut paths_seen = BTreeSet::new();
    let mut acknowledged_safe = Vec::new();
    let mut acknowledged_safe_seen = BTreeSet::new();
    let mut source_roots = Vec::new();
    let mut source_roots_seen = BTreeSet::new();
    let mut contribution: Option<Contribution> = None;
    let mut integration_history = History::Preserve;
    let mut candidates = Candidates::default();
    let mut trailers = Trailers::default();

    for (source, layer) in layers {
        if let Some(raw) = layer.replica {
            sources.record("replica".into(), &source);
            let provisional_enabled = match (replica.provisional_enabled, raw.provisional_enabled) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), _) | (_, Some(true)) => Some(true),
                (None, None) => None,
            };
            let mut protected = replica.protected_targets.clone();
            protected.extend(raw.protected_targets.iter().cloned());
            if source != PROJECT_SOURCE {
                replica = raw;
            }
            replica.provisional_enabled = provisional_enabled;
            protected.sort();
            protected.dedup();
            replica.protected_targets = protected;
        }
        if let Some(defaults) = layer.defaults {
            for table in ["change", "integration"] {
                if let Some(entries) = defaults.get(table).and_then(toml::Value::as_table) {
                    for (key, value) in entries {
                        sources.record(format!("defaults.{table}.{key}={value}"), &source);
                    }
                }
            }
        }
        if let Some(raw) = layer.integration {
            if let Some(shapes) = raw.shapes {
                sources.record(format!("integration.shapes={shapes:?}"), &source);
            }
            if let Some(history) = raw.history {
                sources.record(format!("integration.history={}", history.as_str()), &source);
                if history == History::Squash {
                    integration_history = History::Squash;
                }
            }
        }
        if let Some(raw) = layer.policy {
            let start = policy.tiebreak_reviewers.len();
            append_tiebreak_reviewers(
                &mut policy.tiebreak_reviewers,
                raw.tiebreak_reviewers,
                &source,
            )?;
            for (index, entry) in policy.tiebreak_reviewers[start..].iter().enumerate() {
                sources.record(
                    format!("policy.tiebreak_reviewers[{index}]={}", entry.model),
                    &source,
                );
            }
            if let Some(value) = raw.forbid_self_approval {
                policy.forbid_self_approval |= value;
                sources.record(format!("policy.forbid_self_approval={value}"), &source);
            }
            if let Some(since) = raw.review_clearance_since {
                policy.review_clearance_since = Some(
                    policy
                        .review_clearance_since
                        .map_or(since, |old| old.min(since)),
                );
                sources.record(
                    format!("policy.review_clearance_since={}", since.to_rfc3339()),
                    &source,
                );
            }
            if let Some(DeclaredClearance::Assessed) = raw.review_clearance {
                policy.clearance_coordinates_always |= raw.review_clearance_since.is_none();
                // `assessed` is the stricter reading, and it wins.
                let value = ReviewClearance::Assessed;
                policy.review_clearance = value;
                sources.record(
                    format!("policy.review_clearance={}", value.as_str()),
                    &source,
                );
            }
            if let Some(value) = raw.require_declared_actor {
                policy.require_declared_actor |= value;
                sources.record(format!("policy.require_declared_actor={value}"), &source);
            }
            if let Some(value) = raw.debt_count_threshold {
                debt_count_threshold.push(value);
                sources.record(format!("policy.debt_count_threshold={value}"), &source);
            }
            if let Some(value) = raw.debt_age_threshold_seconds {
                debt_age_threshold_seconds.push(value);
                sources.record(
                    format!("policy.debt_age_threshold_seconds={value}"),
                    &source,
                );
            }
            if let Some(value) = raw.worktree_free_floor_bytes {
                worktree_free_floor_bytes.push(value);
                sources.record(format!("policy.worktree_free_floor_bytes={value}"), &source);
            }
            if let Some(value) = raw.scope_growth_advisory_factor {
                validate_scope_growth_advisory_factor(value, &source)?;
                scope_growth_advisory_factor.push(value);
                sources.record(
                    format!("policy.scope_growth_advisory_factor={value}"),
                    &source,
                );
            }
            if let Some(value) = raw.scope_growth_advisory_lines {
                scope_growth_advisory_lines.push(value);
                sources.record(
                    format!("policy.scope_growth_advisory_lines={value}"),
                    &source,
                );
            }
            if let Some(value) = raw.scope_new_files_advisory {
                scope_new_files_advisory.push(value);
                sources.record(format!("policy.scope_new_files_advisory={value}"), &source);
            }
        }
        if let Some(raw) = layer.review {
            if let Some(rounds) = raw.rounds {
                review.rounds = Some(review.rounds.map_or(rounds, |old| old.min(rounds)));
                sources.record(format!("review.rounds={rounds}"), &source);
            }
            if let Some(max_lines) = raw.final_round_max_lines {
                review.final_round_max_lines = Some(
                    review
                        .final_round_max_lines
                        .map_or(max_lines, |old| old.min(max_lines)),
                );
                sources.record(format!("review.final_round_max_lines={max_lines}"), &source);
            }
            if let Some(entries) = raw.checklist {
                for entry in entries {
                    sources.record(format!("review.checklist[{entry:?}]"), &source);
                    if checklist_seen.insert(entry.clone()) {
                        checklist.push(entry);
                    }
                }
            }
        }
        if let Some(raw) = layer.provenance {
            let mode = raw.git_identity.unwrap_or_default();
            sources.record(
                format!("provenance.git_identity={}", mode.as_str()),
                &source,
            );
            provenance_modes.push(mode);
        }
        if let Some(raw) = layer.contribution {
            // Declaring contribution in either file makes the repository one;
            // squash is the stricter shape and wins over preserve.
            let history = raw.history.unwrap_or_default();
            sources.record(
                format!("contribution.history={}", history.as_str()),
                &source,
            );
            let current = contribution.get_or_insert_with(Contribution::default);
            if history == History::Squash {
                integration_history = History::Squash;
                current.history = History::Squash;
            }
        }
        if let Some(raw) = layer.candidates {
            if let Some(reuse) = raw.evaluation_reuse {
                sources.record(
                    format!("candidates.evaluation_reuse={}", reuse.as_str()),
                    &source,
                );
                // Never reusing is the stricter reading, and it wins.
                if candidates.evaluation_reuse != Some(EvaluationReuse::Never) {
                    candidates.evaluation_reuse = Some(reuse);
                }
            }
        }
        if let Some(raw) = layer.trailers {
            if let Some(value) = raw.auto {
                trailers.auto &= value;
                sources.record(format!("trailers.auto={value}"), &source);
            }
        }
        if let Some(raw) = layer.danger {
            if let Some(entries) = raw.paths {
                for pattern in entries {
                    sources.record(format!("danger.paths[{pattern:?}]"), &source);
                    if paths_seen.insert(pattern.clone()) {
                        paths.push(pattern);
                    }
                }
            }
            if let Some(entries) = raw.acknowledged_safe {
                for pattern in entries {
                    sources.record(format!("danger.acknowledged_safe[{pattern:?}]"), &source);
                    if acknowledged_safe_seen.insert(pattern.clone()) {
                        acknowledged_safe.push(pattern);
                    }
                }
            }
            if let Some(entries) = raw.source_roots {
                for root in entries {
                    sources.record(format!("danger.source_roots[{root:?}]"), &source);
                    if source_roots_seen.insert(root.clone()) {
                        source_roots.push(root);
                    }
                }
            }
        }
    }

    if let Some(contribution) = &mut contribution {
        contribution.history = integration_history;
    }

    policy.debt_count_threshold = debt_count_threshold.into_iter().min();
    policy.debt_age_threshold_seconds = debt_age_threshold_seconds.into_iter().min();
    policy.worktree_free_floor_bytes = worktree_free_floor_bytes.into_iter().max();
    policy.scope_growth_advisory_factor = scope_growth_advisory_factor.into_iter().reduce(f64::min);
    policy.scope_growth_advisory_lines = scope_growth_advisory_lines.into_iter().min();
    policy.scope_new_files_advisory = scope_new_files_advisory.into_iter().min();
    review.checklist = checklist;
    danger.paths = paths;
    danger.acknowledged_safe = acknowledged_safe;
    danger.source_roots = source_roots;

    let git_identity = if provenance_modes
        .iter()
        .any(|mode| matches!(mode, GitIdentityMode::PerActor))
    {
        GitIdentityMode::PerActor
    } else if !provenance_modes.is_empty() {
        GitIdentityMode::Shared
    } else {
        let config = crate::config::load()?;
        if config_declares_git_identity(&config.config_path)? {
            sources.record(
                format!(
                    "provenance.git_identity={}",
                    config.provenance_git_identity.as_str()
                ),
                "<arc-config>/config.toml",
            );
        }
        config.provenance_git_identity
    };

    Ok(PolicyFile {
        replica,
        policy,
        review,
        provenance: ProvenanceBehavior { git_identity },
        danger,
        contribution,
        integration_history,
        candidates,
        trailers,
        sources,
        style_layers,
    })
}

fn config_declares_git_identity(path: &Path) -> Result<bool> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    let config: toml::Value =
        toml::from_str(&text).with_context(|| format!("malformed {}", path.display()))?;
    Ok(config
        .get("provenance")
        .and_then(toml::Value::as_table)
        .is_some_and(|table| table.contains_key("git_identity")))
}

/// What a read must show to discharge debt or authorize integration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewClearance {
    /// Independence and authorship decide.
    #[default]
    Legacy,
    /// Agent capability requires an applicable target ladder. Persons are judged by identity.
    Assessed,
}

impl ReviewClearance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Assessed => "assessed",
        }
    }

    pub fn is_assessed(self) -> bool {
        self == Self::Assessed
    }
}

/// The values a policy file may give `review_clearance`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum DeclaredClearance {
    Assessed,
}

/// Policy that applies to every change in the repository.
#[derive(Debug, Default, Deserialize)]
pub struct Policy {
    #[serde(default)]
    pub tiebreak_reviewers: Vec<TiebreakReviewer>,
    #[serde(default)]
    pub forbid_self_approval: bool,
    /// `[policy] review_clearance`. Only `"assessed"` may be declared; the
    /// key absent is [`ReviewClearance::Legacy`].
    #[serde(default)]
    pub review_clearance: ReviewClearance,
    #[serde(default)]
    pub review_clearance_since: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip)]
    pub clearance_coordinates_always: bool,
    /// Refuse to record an event whose effective author nobody declared.
    /// Opt-in, like `forbid_self_approval`: a local ledger cannot verify who
    /// an actor claims to be, but it can decline to invent one.
    #[serde(default)]
    pub require_declared_actor: bool,
    /// Raise debt summaries to advisory priority when more than this many
    /// obligations are outstanding. The comparison is strict so the declared
    /// limit itself remains ordinary.
    #[serde(default)]
    pub debt_count_threshold: Option<usize>,
    /// Raise debt summaries to advisory priority when the oldest obligation is
    /// older than this many seconds. The comparison is strict so the declared
    /// age itself remains ordinary.
    #[serde(default)]
    pub debt_age_threshold_seconds: Option<u64>,
    /// Free bytes below which `arc begin` warns that creating another
    /// worktree is about to add to a filesystem that is running out. Opt-in:
    /// the default is no floor and no warning, because a threshold guessed
    /// per-project by arc would fire wrong everywhere. The floor is never a
    /// refusal — the operator decides with the number, not instead of it.
    #[serde(default)]
    pub worktree_free_floor_bytes: Option<u64>,
    /// Advisory-only post-review growth ratio threshold relative to the change
    /// anchor (`latest.total_lines / anchor.total_lines`). Validated finite and
    /// greater than `1.0`. Never blocks integration.
    #[serde(default)]
    pub scope_growth_advisory_factor: Option<f64>,
    /// Advisory-only minimum added-line floor since the change anchor before
    /// `scope_growth_advisory_factor` fires (or on its own when no factor is
    /// declared). Never blocks integration.
    #[serde(default)]
    pub scope_growth_advisory_lines: Option<u64>,
    /// Advisory-only minimum count of newly touched paths since the change
    /// anchor that triggers a `scope-growth` advisory. Never blocks
    /// integration.
    #[serde(default)]
    pub scope_new_files_advisory: Option<usize>,
}

impl Policy {
    pub fn clearance_coordinate_required(&self, at: chrono::DateTime<chrono::Utc>) -> bool {
        self.review_clearance.is_assessed()
            && (self.clearance_coordinates_always
                || self.review_clearance_since.is_none_or(|since| at >= since))
    }
}

#[derive(Debug, Default)]
pub struct Review {
    pub rounds: Option<std::num::NonZeroU32>,
    pub final_round_max_lines: Option<std::num::NonZeroU64>,
    pub checklist: Vec<String>,
}

/// The clearance rule the operator policy at `path` declares, for a ledger
/// read without a checkout whose project policy could be layered under it.
/// A file it cannot read leaves the stricter rule.
pub fn operator_clearance(path: &Path) -> ReviewClearance {
    let declared = || -> Result<ReviewClearance> {
        let Some(text) = read_optional(path)? else {
            return Ok(ReviewClearance::Legacy);
        };
        let layer = toml::from_str::<PolicyLayer>(&text)?;
        Ok(
            match layer.policy.and_then(|policy| policy.review_clearance) {
                Some(DeclaredClearance::Assessed) => ReviewClearance::Assessed,
                None => ReviewClearance::Legacy,
            },
        )
    };
    declared().unwrap_or(ReviewClearance::Assessed)
}

/// Read publishing grants and review trust exclusively from operator policy.
pub fn replica_at(path: &Path) -> Result<crate::import_authorization::ReplicaPolicy> {
    let Some(text) = read_optional(path)? else {
        return Ok(Default::default());
    };
    let document: toml::Value =
        toml::from_str(&text).with_context(|| format!("malformed {}", path.display()))?;
    let replica: crate::import_authorization::ReplicaPolicy = match document.get("replica") {
        Some(value) => value
            .clone()
            .try_into()
            .with_context(|| format!("invalid {}: replica", path.display()))?,
        None => Default::default(),
    };
    replica
        .validate()
        .with_context(|| format!("invalid {}: replica", path.display()))?;
    Ok(replica)
}

/// Serialize operator policy replacement with import admission.
pub struct PublicationLock(std::fs::File);
impl Drop for PublicationLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
pub fn lock_publication(path: &Path) -> Result<PublicationLock> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let parent = path.parent().context("operator policy has no parent")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let lock_path = parent.join("import-publication.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .with_context(|| {
            format!(
                "cannot open operator policy publication lock {}",
                lock_path.display()
            )
        })?;
    crate::store::wait_for_lock(
        &file,
        &lock_path,
        "operator policy publication",
        crate::store::LOCK_TIMEOUT,
        crate::store::LockMode::Exclusive,
    )?;
    Ok(PublicationLock(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_star_slash_matches_zero_directories() {
        // gitignore semantics: `**/` spans zero or more directories, so a
        // direct child matches. A miss here would silently lower a gate.
        assert!(glob_match("src/**/*.rs", "src/mod.rs"));
        assert!(glob_match("src/**/*.rs", "src/commands/mod.rs"));
        assert!(glob_match("src/**/*.rs", "src/a/b/c.rs"));
        assert!(!glob_match("src/**/*.rs", "src/mod.txt"));
        // A trailing slash keeps wildcards working ahead of it.
        assert!(glob_match("src/*/", "src/commands/mod.rs"));
        assert!(!glob_match("src/*/", "src/mod.rs"));
    }

    #[test]
    fn globs_match_segments_and_trees() {
        assert!(glob_match("src/store.rs", "src/store.rs"));
        assert!(!glob_match("src/store.rs", "src/store_extra.rs"));
        // `*` stops at a separator; `**` spans them.
        assert!(glob_match("src/*.rs", "src/state.rs"));
        assert!(!glob_match("src/*.rs", "src/commands/mod.rs"));
        assert!(glob_match("src/**/*.rs", "src/commands/mod.rs"));
        assert!(glob_match("src/**", "src/commands/mod.rs"));
        // A trailing `/` names a directory and everything beneath it.
        assert!(glob_match("src/commands/", "src/commands/mod.rs"));
        assert!(!glob_match("src/commands/", "src/commands.rs"));
    }

    #[test]
    fn matching_reports_only_declared_hits_once_and_sorted() {
        let danger = Danger {
            paths: vec!["src/state.rs".into(), "src/commands/".into()],
            ..Danger::default()
        };
        let hits = danger.matching(vec![
            "README.md",
            "src/commands/integrate.rs",
            "src/state.rs",
            "src/commands/integrate.rs",
        ]);
        assert_eq!(hits, vec!["src/commands/integrate.rs", "src/state.rs"]);
        assert!(danger.matching(vec!["README.md"]).is_empty());
    }

    #[test]
    fn project_policy_requires_independent_review_for_declaration_files() {
        let project: PolicyLayer = toml::from_str(include_str!("../.arc/policy.toml")).unwrap();
        let danger = project.danger.unwrap();
        let paths = danger.paths.unwrap();
        assert!(paths.contains(&".arc/gates.toml".to_string()));
        assert!(paths.contains(&".arc/policy.toml".to_string()));
    }
    /// The start point is inclusive; the instant before it remains legacy record admission.
    #[test]
    fn clearance_cutoff_is_inclusive() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-10-07T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let policy = Policy {
            review_clearance: ReviewClearance::Assessed,
            review_clearance_since: Some(at),
            ..Default::default()
        };
        assert!(!policy.clearance_coordinate_required(at - chrono::TimeDelta::nanoseconds(1)));
        assert!(policy.clearance_coordinate_required(at));
    }
    #[test]
    fn clearance_cutoff_absent_requires_coordinates_from_enablement() {
        let policy = Policy {
            review_clearance: ReviewClearance::Assessed,
            ..Default::default()
        };
        assert!(policy.clearance_coordinate_required(chrono::Utc::now()));
    }
    #[test]
    fn clearance_cutoff_does_nothing_without_assessed_policy() {
        assert!(!Policy::default().clearance_coordinate_required(chrono::Utc::now()));
    }

    #[test]
    fn trailers_auto_defaults_true_and_false_wins_across_layers() {
        let dir = tempfile::tempdir().unwrap();
        let operator = dir.path().join("operator-policy.toml");
        let empty = layered_with_operator(&operator, None).unwrap();
        assert!(empty.trailers.auto);
        assert!(empty.sources.as_map().is_empty());

        let project_false = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[trailers]\nauto = false\n".into(),
            )),
        )
        .unwrap();
        assert!(!project_false.trailers.auto);
        assert_eq!(
            project_false.sources.sources_for("trailers.auto=false"),
            vec![".arc/policy.toml".to_string()]
        );

        fs::write(&operator, "[trailers]\nauto = true\n").unwrap();
        let layered_false_wins = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[trailers]\nauto = false\n".into(),
            )),
        )
        .unwrap();
        assert!(!layered_false_wins.trailers.auto);

        fs::write(&operator, "[trailers]\nauto = false\n").unwrap();
        let operator_disables = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[trailers]\nauto = true\n".into(),
            )),
        )
        .unwrap();
        assert!(!operator_disables.trailers.auto);

        assert!(validate_operator_text("[trailers]\nauto = false\n").is_ok());
        assert!(validate_operator_text("[trailers]\nauto = \"yes\"\n").is_err());
        assert!(validate_operator_text("[trailers]\nunknown = true\n").is_err());
    }

    #[test]
    fn scope_growth_advisory_thresholds_validate_and_layer_strictest() {
        assert!(validate_operator_text("[policy]\nscope_growth_advisory_factor = 1.0\n").is_err());
        assert!(validate_operator_text("[policy]\nscope_growth_advisory_factor = 0.5\n").is_err());
        assert!(validate_operator_text("[policy]\nscope_growth_advisory_factor = nan\n").is_err());
        assert!(validate_operator_text("[policy]\nscope_growth_advisory_factor = inf\n").is_err());
        assert!(validate_operator_text("[policy]\nscope_growth_advisory_factor = 1.5\n").is_ok());

        let dir = tempfile::tempdir().unwrap();
        let operator = dir.path().join("operator-policy.toml");
        fs::write(
            &operator,
            "[policy]\nscope_growth_advisory_factor = 1.5\nscope_growth_advisory_lines = 40\nscope_new_files_advisory = 2\n",
        )
        .unwrap();
        let layered = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[policy]\nscope_growth_advisory_factor = 2.0\nscope_growth_advisory_lines = 25\nscope_new_files_advisory = 4\n".into(),
            )),
        )
        .unwrap();
        assert_eq!(layered.policy.scope_growth_advisory_factor, Some(1.5));
        assert_eq!(layered.policy.scope_growth_advisory_lines, Some(25));
        assert_eq!(layered.policy.scope_new_files_advisory, Some(2));
    }

    #[test]
    fn unknown_policy_toml_keys_are_refused() {
        for bad in [
            "[polcy]\nforbid_self_approval = true\n",
            "[policy]\nforbid_self_approvals = true\n",
            "[review]\nround = 2\n",
            "[danger]\npath = [\"src/**\"]\n",
            "[integration]\nshape = \"ff-only\"\n",
            "[candidates]\nreuse = \"never\"\n",
            "[contribution]\nmode = \"squash\"\n",
            "[provenance]\nidentity = \"shared\"\n",
            "[git]\nunknown = true\n",
        ] {
            assert!(
                validate_operator_text(bad).is_err(),
                "expected refusal for {bad:?}"
            );
            let dir = tempfile::tempdir().unwrap();
            let operator = dir.path().join("operator-policy.toml");
            assert!(
                layered_with_operator(&operator, Some((".arc/policy.toml".into(), bad.into())))
                    .is_err(),
                "expected project-layer refusal for {bad:?}"
            );
        }

        // Valid git and operator gate tables remain accepted.
        assert!(validate_operator_text("[git]\nallow_local_identity = true\n").is_ok());
        assert!(validate_operator_text("[gates.unit]\ncommand = \"true\"\n").is_ok());
        assert!(validate_operator_text("[budget]\nraise = \"0%\"\n").is_ok());
    }

    #[test]
    fn review_rounds_layers_strictest_minimum() {
        let dir = tempfile::tempdir().unwrap();
        let operator = dir.path().join("operator-policy.toml");

        fs::write(&operator, "[review]\nrounds = 5\n").unwrap();
        let project_stricter = layered_with_operator(
            &operator,
            Some((".arc/policy.toml".into(), "[review]\nrounds = 2\n".into())),
        )
        .unwrap();
        assert_eq!(project_stricter.review.rounds, std::num::NonZeroU32::new(2));

        fs::write(&operator, "[review]\nrounds = 1\n").unwrap();
        let operator_stricter = layered_with_operator(
            &operator,
            Some((".arc/policy.toml".into(), "[review]\nrounds = 4\n".into())),
        )
        .unwrap();
        assert_eq!(
            operator_stricter.review.rounds,
            std::num::NonZeroU32::new(1)
        );
    }

    #[test]
    fn danger_source_roots_enforce_path_boundary() {
        let danger = Danger {
            paths: vec!["src/danger.rs".into()],
            acknowledged_safe: vec![],
            source_roots: vec!["src".into()],
        };
        assert!(
            danger.classification_problem(b"src/unclassified.rs")
                == Some(ClassificationProblem::Unclassified)
        );
        assert!(danger.classification_problem(b"src") == Some(ClassificationProblem::Unclassified));
        assert!(danger.classification_problem(b"src_extra/foo.rs").is_none());
        assert!(danger.classification_problem(b"src/danger.rs").is_none());

        let trailing_slash = Danger {
            paths: vec![],
            acknowledged_safe: vec![],
            source_roots: vec!["src/".into()],
        };
        assert!(
            trailing_slash.classification_problem(b"src/file.rs")
                == Some(ClassificationProblem::Unclassified)
        );
        assert!(trailing_slash
            .classification_problem(b"src_extra/foo.rs")
            .is_none());
        assert!(trailing_slash.classification_problem(b"src").is_none());
    }

    #[test]
    fn replica_layering_preserves_project_provisional_enabled_when_operator_omits_it() {
        let dir = tempfile::tempdir().unwrap();
        let operator = dir.path().join("operator-policy.toml");
        fs::write(
            &operator,
            "[replica]\ntrusted_review_replicas = [\"peer-1\"]\nprotected_targets = [\"op-target\"]\n",
        )
        .unwrap();

        let layered = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[replica]\nprovisional_enabled = true\nprotected_targets = [\"proj-target\"]\n"
                    .into(),
            )),
        )
        .unwrap();
        assert_eq!(layered.replica.provisional_enabled, Some(true));
        assert_eq!(layered.replica.trusted_review_replicas, vec!["peer-1"]);
        assert_eq!(
            layered.replica.protected_targets,
            vec!["op-target", "proj-target"]
        );

        // Explicit false on either layer still wins.
        fs::write(&operator, "[replica]\nprovisional_enabled = false\n").unwrap();
        let operator_disabled = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[replica]\nprovisional_enabled = true\n".into(),
            )),
        )
        .unwrap();
        assert_eq!(operator_disabled.replica.provisional_enabled, Some(false));

        fs::write(&operator, "[replica]\nprovisional_enabled = true\n").unwrap();
        let project_disabled = layered_with_operator(
            &operator,
            Some((
                ".arc/policy.toml".into(),
                "[replica]\nprovisional_enabled = false\n".into(),
            )),
        )
        .unwrap();
        assert_eq!(project_disabled.replica.provisional_enabled, Some(false));
    }

    #[test]
    fn glob_match_handles_pathological_wildcards_linearly() {
        assert!(!glob_match(
            "**/**/**/**/**/**/**/**/**/**/**/**/x",
            "a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/y"
        ));
        assert!(!glob_match(
            "*/*/*/*/*/*/*/*/*/*/*/*/*/*/*/*/x",
            "a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/y"
        ));
        assert!(glob_match("", ""));
        assert!(!glob_match("", "a"));
        assert!(glob_match("**", ""));
        assert!(glob_match("**", "a/b/c"));
        assert!(glob_match("***", "a/b"));
        assert!(glob_match("src/**/a/*.rs", "src/a/x.rs"));
        assert!(glob_match("src/**/a/*.rs", "src/m/n/a/x.rs"));
        assert!(!glob_match("src/**/a/*.rs", "src/m/n/a/b/x.rs"));
    }
}
