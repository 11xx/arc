use super::*;

pub(super) const WORK_INTENT_SCHEMA: &str = "arc-work-intent/1";

/// Advisory access declarations. Both CLI and persisted values pass through
/// the same decoder before they can participate in a comparison.
#[derive(Debug, Clone, Serialize)]
pub struct WorkIntent {
    schema: String,
    pub(crate) entries: Vec<Access>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessKind {
    Path,
    Directory,
    Contract,
    Resource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    Read,
    Write,
    Shared,
    Exclusive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub kind: AccessKind,
    pub name: String,
    pub mode: AccessMode,
}

impl Access {
    pub(crate) fn valid(&self) -> bool {
        use AccessKind::*;
        use AccessMode::*;
        fn label(s: &str) -> bool {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        }
        if self.name.len() > 256 {
            return false;
        }
        match self.kind {
            Path | Directory => {
                matches!(self.mode, Read | Write)
                    && validate_overlay_path(&self.name).is_ok()
                    && !self.name.contains(['~', ':', '\u{fffd}', '$'])
                    && !self.name.chars().any(char::is_control)
                    && self
                        .name
                        .split('/')
                        .all(|p| p.trim() == p && !p.eq_ignore_ascii_case(".git"))
            }
            Contract => {
                matches!(self.mode, Read | Write)
                    && self
                        .name
                        .split_once(':')
                        .is_some_and(|(ns, key)| label(ns) && label(key))
            }
            Resource => {
                matches!(self.mode, Shared | Exclusive)
                    && self
                        .name
                        .split_once(':')
                        .is_some_and(|(ns, key)| matches!(ns, "host" | "account") && label(key))
            }
        }
    }
}

impl<'de> Deserialize<'de> for WorkIntent {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            schema: String,
            entries: Vec<Access>,
        }
        let invalid = || serde::de::Error::custom("invalid arc-work-intent/1 declaration");
        let Input { schema, entries } = Input::deserialize(d).map_err(|_| invalid())?;
        let mut seen = std::collections::BTreeSet::new();
        if schema != WORK_INTENT_SCHEMA
            || !(1..=64).contains(&entries.len())
            || !entries
                .iter()
                .all(|entry| entry.valid() && seen.insert((entry.kind, &entry.name)))
        {
            return Err(invalid());
        }
        Ok(Self { schema, entries })
    }
}

impl WorkIntent {
    /// A missing field preserves an undeclared assignment. An explicit null
    /// or a declaration copied onto another event cannot bind a subject.
    pub(crate) fn check_dispatch(value: &serde_json::Value) -> anyhow::Result<()> {
        if let Some(intent) = value.get("work_intent") {
            anyhow::ensure!(
                value["event_type"] == "run-dispatched"
                    && value["change_id"] == crate::store::Store::REPOSITORY_SCOPE
                    && intent.is_object()
                    && ["change", "fork", "range", "journal"]
                        .iter()
                        .filter(|field| !value[**field].is_null())
                        .count()
                        == 1,
                "work intent requires one repository dispatch subject"
            );
        }
        Ok(())
    }

    pub(crate) fn parse(raw: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(raw.len() <= 32768, "intent exceeds 32768 bytes");
        serde_json::from_str(raw).map_err(|_| {
            anyhow::anyhow!("invalid arc-work-intent/1 declaration, see arc coordinate --help")
        })
    }
}

/// Where work was discussed, as identifiers arc stores and never resolves.
///
/// A thread belongs to some external system — a remote UI, a chat service, a
/// forge issue tracker. Arc records the scheme and the id so a reader can
/// take them to that system, and makes no network call, fetches no URL, and
/// reads no transcript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalThreadRef {
    /// The system the thread belongs to, e.g. `t3` or `github`.
    pub scheme: String,
    /// The thread's identifier within that system, opaque to arc.
    pub id: String,
}

/// The earlier ledger fact that caused a brief version. Each variant names a
/// specific object rather than a generic edge, so replay can validate the
/// reference against the kind it claims to be.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BriefCause {
    Operator {
        source: Box<crate::operator_corrections::Source>,
    },
    Finding {
        finding_id: String,
    },
    Verdict {
        event_id: String,
    },
    BlockedOnStage {
        event_id: String,
    },
    External {
        summary: String,
    },
    Forge {
        source: crate::forge_observation::ForgeSource,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcceptanceProbe {
    pub name: String,
    pub command: String,
    #[serde(
        default,
        alias = "budget",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::gate_budget::deserialize_ms"
    )]
    pub budget_ms: Option<u64>,
    #[serde(
        default,
        alias = "timeout",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_probe_timeout"
    )]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_paths: Vec<String>,
}

/// Validate a repository-relative normalized file path for acceptance-probe
/// baseline overlay.
///
/// Rejects empty entries, leading or trailing `/`, empty segments (`//`), `.`
/// or `..` segments, backslashes, NUL/newline characters, and `.git` paths.
pub fn validate_overlay_path(raw: &str) -> anyhow::Result<String> {
    if raw.is_empty() || raw.trim().is_empty() {
        anyhow::bail!("probe overlay path cannot be empty");
    }
    if raw.contains(['\0', '\n', '\r']) {
        anyhow::bail!("probe overlay path {raw:?} contains invalid control characters");
    }
    if raw.contains('\\') {
        anyhow::bail!("probe overlay path {raw:?} cannot contain backslashes; use `/` separators");
    }
    if raw.starts_with('/') {
        anyhow::bail!(
            "probe overlay path {raw:?} must be repo-relative (leading `/` is not allowed)"
        );
    }
    if raw.ends_with('/') {
        anyhow::bail!("probe overlay path {raw:?} must name a file, not a directory");
    }
    for (index, segment) in raw.split('/').enumerate() {
        if segment.is_empty() {
            anyhow::bail!("probe overlay path {raw:?} cannot contain empty path segments (`//`)");
        }
        if segment == "." || segment == ".." {
            anyhow::bail!("probe overlay path {raw:?} cannot contain `.` or `..` segments");
        }
        if index == 0 && segment == ".git" {
            anyhow::bail!("probe overlay path {raw:?} cannot target `.git`");
        }
    }
    Ok(raw.to_string())
}

/// Format a canonical `<series-file>:<item>` probe item reference for human
/// display as `<topic>:<item>`.
pub fn short_probe_item_ref(reference: &str) -> String {
    match reference.rsplit_once(':') {
        Some((series, item)) => {
            let topic = crate::journal::parse_artifact_name(series)
                .map(|(_, topic, _)| topic)
                .unwrap_or_else(|| series.to_string());
            format!("{topic}:{item}")
        }
        None => reference.to_string(),
    }
}

impl AcceptanceProbe {
    pub fn display_suffix(&self) -> String {
        let mut parts = Vec::new();
        if let Some(ms) = self.budget_ms {
            parts.push(format!("budget {}", crate::gate_budget::duration(ms)));
        }
        if let Some(seconds) = self.timeout_seconds {
            parts.push(format!(
                "timeout {}",
                crate::commands::format_duration(seconds)
            ));
        }
        if !self.items.is_empty() {
            let formatted = self
                .items
                .iter()
                .map(|item| short_probe_item_ref(item))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("for {formatted}"));
        }
        if !self.overlay_paths.is_empty() {
            parts.push(format!("overlay {}", self.overlay_paths.join(", ")));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    }
}

pub(super) fn deserialize_probe_timeout<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<u64>, D::Error> {
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value {
        Text(String),
        Seconds(u64),
    }
    Option::<Value>::deserialize(de)?
        .map(|value| match value {
            Value::Text(raw) => crate::commands::parse_duration(&raw).map_err(D::Error::custom),
            Value::Seconds(seconds) if seconds > 0 && seconds <= i64::MAX as u64 => Ok(seconds),
            Value::Seconds(0) => Err(D::Error::custom("timeout must be positive")),
            Value::Seconds(_) => Err(D::Error::custom("timeout is too large")),
        })
        .transpose()
}

/// Policy mode for sibling-site verification declared by a brief scaffold.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SiblingsMode {
    Enforce,
    Advisory,
}

impl SiblingsMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Advisory => "advisory",
        }
    }
}

/// One sibling-site disposition declared in a brief's `siblings` fenced block.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SiblingEntry {
    Changed { path: String },
    Unaffected { path: String, reason: String },
    Deferred { path: String, target: String },
}

impl SiblingEntry {
    #[allow(dead_code)]
    pub fn path(&self) -> &str {
        match self {
            SiblingEntry::Changed { path }
            | SiblingEntry::Unaffected { path, .. }
            | SiblingEntry::Deferred { path, .. } => path,
        }
    }
}

/// A planner coordinate carried by a portable plan header and its typed
/// journal event. Missing coordinates are genuinely unavailable and are
/// omitted rather than replaced with an invented identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannerIdentity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl PlannerIdentity {
    pub(crate) fn validate_coordinates(&self, acting_session: Option<&str>) -> anyhow::Result<()> {
        use crate::coordinate::{actor_defect, is_placeholder, model_defect};
        let coordinates = [
            ("actor", &self.actor),
            ("harness", &self.harness),
            ("session", &self.session),
            ("model", &self.model),
        ];
        if coordinates.iter().all(|(_, value)| value.is_none()) {
            anyhow::bail!("planner metadata must name at least one coordinate");
        }
        for (field, value) in coordinates {
            if value
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                anyhow::bail!("planner {field} must be a nonempty string");
            }
        }
        let defect = [("harness", &self.harness), ("session", &self.session)]
            .into_iter()
            .find_map(|(field, value)| {
                value
                    .as_deref()
                    .filter(|value| is_placeholder(value))
                    .map(|value| (field, value, "a placeholder is not a coordinate"))
            })
            .or_else(|| {
                let actor = self.actor.as_deref()?;
                actor_defect(actor).map(|defect| ("actor", actor, defect.reason()))
            })
            .or_else(|| {
                let model = self.model.as_deref()?;
                model_defect(model, self.session.as_deref())
                    .or_else(|| model_defect(model, acting_session))
                    .map(|defect| ("model", model, defect.reason()))
            });
        if let Some((field, value, reason)) = defect {
            anyhow::bail!("{field} {value:?}: {reason}");
        }
        Ok(())
    }

    pub fn key(
        &self,
    ) -> (
        &Option<String>,
        &Option<String>,
        &Option<String>,
        &Option<String>,
    ) {
        (&self.actor, &self.harness, &self.session, &self.model)
    }
}

/// The immutable plan bytes and planner metadata captured by a selected
/// brief. A later edit to the source plan cannot change this snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_rounds: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_round_max_lines: Option<std::num::NonZeroU64>,
    pub anchor: Option<String>,
    pub journal_dir: String,
    pub filename: String,
    pub slice: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planners: Vec<PlannerIdentity>,
    pub planner_status: String,
    pub provenance_basis: String,
}

impl PlanSource {
    pub(crate) fn validated(&self) -> Self {
        let mut source = self.clone();
        if source
            .planners
            .iter()
            .any(|planner| planner.validate_coordinates(None).is_err())
        {
            source.planners.clear();
            source.planner_status = "malformed".to_string();
        }
        source
    }

    pub fn planner_trailers(&self) -> Vec<String> {
        if !matches!(self.planner_status.as_str(), "ok" | "corrected")
            || self
                .planners
                .iter()
                .any(|planner| planner.validate_coordinates(None).is_err())
        {
            return Vec::new();
        }
        let mut lines: Vec<_> = self
            .planners
            .iter()
            .filter_map(|p| {
                let harness = p.harness.as_deref()?;
                let model = p.model.as_deref()?;
                if harness.contains(['\n', '\r']) || model.contains(['\n', '\r']) {
                    return None;
                }
                Some(format!("Assisted-by: {harness}:{model} (planner)"))
            })
            .collect();
        lines.sort();
        lines.dedup();
        lines
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BlockerRef {
    Brief { brief_event_id: String },
    Finding { finding_id: String },
    Change { change_id: String },
    External,
}
