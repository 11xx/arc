use super::*;

/// A model a read's independence is judged under: the model the read
/// records, or, with `declared`, the one its reader's session store observed
/// where the read recorded `declared`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderModel {
    pub model: String,
    pub declared: Option<String>,
}

impl ReaderModel {
    /// The models a read recording `recorded`, whose reader's session store
    /// observed `observed` where it contradicted the record, is judged under.
    /// Models compare without effort, so an observation naming the recorded
    /// model at another effort adds none.
    pub fn judged(recorded: Option<&str>, observed: Option<&str>) -> Vec<ReaderModel> {
        let named = |model: &str| model.split('#').next().unwrap_or(model).trim().to_string();
        let mut models: Vec<ReaderModel> = recorded
            .map(|model| ReaderModel {
                model: model.to_string(),
                declared: None,
            })
            .into_iter()
            .collect();
        if let (Some(recorded), Some(observed)) = (recorded, observed) {
            if named(observed) != named(recorded) {
                models.push(ReaderModel {
                    model: observed.to_string(),
                    declared: Some(recorded.to_string()),
                });
            }
        }
        models
    }

    /// The model, and for an observed one what was declared instead, as the
    /// subject of a sentence.
    pub fn described(&self) -> String {
        match &self.declared {
            None => format!("model {:?}", self.model),
            Some(declared) => format!(
                "model {:?}, which the reader's session store observed where {declared:?} was \
                 declared,",
                self.model
            ),
        }
    }
}

/// Model identity and the evidence observed when an event was written.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelAttribution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(flatten)]
    pub provenance: ModelProvenance,
    /// The store's verdict on the session the model was resolved against, as
    /// the resolving write saw it; `None` when no harness and session were
    /// asked about. An event keeps the verdict in its own session fields, so
    /// it is no part of this value's serialized form and a value rebuilt
    /// from an event carries none.
    #[serde(skip)]
    pub session_verdict: Option<SessionVerdict>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelProvenance {
    /// The recorder's own model when the ledger event declares a sessionless worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorder_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_source: Option<ModelSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_observation: Option<ModelObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_disagreement: Option<ModelDisagreement>,
    /// Why write-time model resolution could not establish a model when no
    /// model was identified for the attributed subject. Absent when a model
    /// was recorded, when no store lookup ran, or on historical events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_unavailable: Option<ModelUnavailable>,
}

/// Typed, bounded cause when write-time model lookup could not identify a
/// model. Kept distinct from session corroboration, the recording actor, and
/// any represented subject.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelUnavailable {
    pub kind: ModelUnavailableKind,
    pub source: ModelUnavailableSource,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookup_coverage: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelUnavailableKind {
    /// The corroborated recording carries no model selection to attribute.
    NotRecorded,
    /// The corroborated Claude recording carried no model selection after the
    /// bounded flush wait.
    NotRecordedAfterWait,
    /// One or more unfinished subagents share the session id, leaving the
    /// acting shell's model ambiguous.
    SubagentActivity,
    /// Bounded backward metadata scan reached its page limit without finding a
    /// model selection.
    ScanLimit,
    /// The recording head was not read inside the bounded read window.
    OutsideRead,
    /// The recording named a placeholder or session id where a model belongs.
    DefectiveModel,
    /// Arc reads no session store for the named harness.
    NoStore,
    /// The harness's session store holds no recording for the session id.
    NoRecording,
    /// Store resolution, transcript reading, or subagent lineage reading could
    /// not complete.
    LookupUnresolved,
    /// A live harness environment variable is set but not valid Unicode.
    LiveEnvUnreadable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelUnavailableSource {
    SessionStore,
    Recording,
    LiveEnv,
}

impl ModelUnavailableKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRecorded => "not-recorded",
            Self::NotRecordedAfterWait => "not-recorded-after-wait",
            Self::SubagentActivity => "subagent-activity",
            Self::ScanLimit => "scan-limit",
            Self::OutsideRead => "outside-read",
            Self::DefectiveModel => "defective-model",
            Self::NoStore => "no-store",
            Self::NoRecording => "no-recording",
            Self::LookupUnresolved => "lookup-unresolved",
            Self::LiveEnvUnreadable => "live-env-unreadable",
        }
    }
}

impl ModelUnavailable {
    /// Whether a write carrying this cause should emit a once-per-invocation
    /// stderr notice. Harnesses arc reads no session store for record the
    /// cause on the event without warning on every write.
    pub fn should_warn_stderr(&self) -> bool {
        !matches!(self.kind, ModelUnavailableKind::NoStore)
    }

    /// The diagnostic text `arc env` prints after `# unavailable: `.
    pub fn env_line(&self) -> String {
        match self.kind {
            ModelUnavailableKind::LookupUnresolved => format!(
                "the session store could not resolve or read this id: {}",
                self.reason
            ),
            _ => self.reason.clone(),
        }
    }

    /// One-line explanation for `arc log`.
    pub fn log_line(&self) -> String {
        let mut line = format!(
            "model unavailable ({}): {}",
            self.kind.as_str(),
            self.reason
        );
        if let Some(coverage) = &self.lookup_coverage {
            line.push_str(&format!("; lookup coverage: {coverage}"));
        }
        line
    }

    /// Concise stderr explanation for a write whose model lookup named no
    /// model, naming the represented subject separately when delegated.
    pub fn stderr_line(&self, on_behalf_of: Option<&str>) -> String {
        let mut line = match on_behalf_of {
            Some(subject) => format!(
                "model unavailable for {subject} ({}): {}",
                self.kind.as_str(),
                self.reason
            ),
            None => format!(
                "model unavailable ({}): {}",
                self.kind.as_str(),
                self.reason
            ),
        };
        if let Some(coverage) = &self.lookup_coverage {
            line.push_str(&format!("; lookup coverage: {coverage}"));
        }
        line
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelSource {
    Flag,
    Env,
    Resolved,
}

impl ModelSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Env => "env",
            Self::Resolved => "resolved",
        }
    }
}

/// A selection endpoint from the recording, with its bounded-read coverage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelObservation {
    pub observed: String,
    pub timestamp: Option<String>,
    pub native_id: Option<String>,
    pub head_read: bool,
    pub turn_start: Option<String>,
    pub turn_native_id: Option<String>,
    pub turn_relation: ModelTurnRelation,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelTurnRelation {
    Inside,
    Before,
    Unknown,
}

impl ModelObservation {
    pub fn line(&self, session: Option<&str>) -> String {
        let relation = match self.turn_relation {
            ModelTurnRelation::Inside => "inside the acting turn",
            ModelTurnRelation::Before => "from an earlier turn; effort may have changed since",
            ModelTurnRelation::Unknown => {
                "observation timestamp or acting turn boundary unavailable in the bounded read"
            }
        };
        let coverage = if self.head_read {
            ""
        } else {
            "; recording head not read; earlier selections may be outside the read"
        };
        format!(
            "observed: {} at {} id {} ({relation}{coverage})",
            crate::coordinate::display_model(
                None,
                Some(&self.observed),
                session,
                crate::coordinate::ModelStyle::Coordinate
            ),
            self.timestamp.as_deref().unwrap_or("unknown timestamp"),
            self.native_id.as_deref().unwrap_or("unknown native id"),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelDisagreement {
    pub declared: String,
    pub observed: String,
}

/// What a harness's own session store said about a session id.
///
/// A session id reaches arc through the environment, so it can be a stale
/// export, a nested harness, or a wrapper passing its environment down. The
/// store is the only witness that the id names a session the harness wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionResolution {
    /// The store resolved a recording for the id.
    Corroborated,
    /// No recording for the id resolved in the store.
    Uncorroborated,
    /// The lookup or read could not decide whether the store holds the id.
    Unresolved,
}

/// The store's answer for one session id, carrying why it fell short of
/// corroboration wherever it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionVerdict {
    Corroborated,
    Uncorroborated(String),
    Unresolved(String),
}

impl SessionVerdict {
    pub fn resolution(&self) -> SessionResolution {
        match self {
            Self::Corroborated => SessionResolution::Corroborated,
            Self::Uncorroborated(_) => SessionResolution::Uncorroborated,
            Self::Unresolved(_) => SessionResolution::Unresolved,
        }
    }

    /// Why the store did not corroborate the id; `None` when it did.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Corroborated => None,
            Self::Uncorroborated(reason) | Self::Unresolved(reason) => Some(reason),
        }
    }
}

/// How the acting identity on an event was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActorSource {
    /// Declared on the command line.
    Flag,
    /// Declared through `ARC_ACTOR`.
    Env,
    /// Nobody declared one and no harness session was known, so arc used
    /// `git config user.name`. This is the Git identity of whoever configured
    /// the checkout, not a claim about who acted.
    GitFallback,
    /// Nobody declared one, so arc named the harness session the command ran
    /// in, as `<harness>:<session>`. It names the acting agent session, but
    /// it is arc's inference from the environment, not anybody's claim.
    Derived,
    /// Nobody declared one, no harness session was known, and Git has no
    /// `user.name`: no actor was established. An event records an actor, so a
    /// write refuses before it records one; this value is never on an event.
    Absent,
}

impl ActorSource {
    /// Whether someone offered this identity, as opposed to arc inventing it. An assumed one names a person
    /// who never said they did anything.
    pub fn declared(self) -> bool {
        matches!(self, Self::Flag | Self::Env)
    }

    /// Where arc took an identity nobody declared, for the lines that announce
    /// or refuse one.
    pub fn assumed_from(self) -> Option<&'static str> {
        match self {
            Self::Flag | Self::Env => None,
            Self::GitFallback => Some("git config user.name"),
            Self::Derived => Some("the harness session"),
            Self::Absent => None,
        }
    }
}
