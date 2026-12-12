//! Explicit deployment facts. A reference belongs to one local series item.
//! The observer's clock and basis are independent of the journal writer.
use super::*;
use anyhow::ensure;
use serde_json::{json, Value};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Build {
    Digest(String),
    Git {
        repository: String,
        revision: String,
        tree: String,
        clean: bool,
    },
}

impl Build {
    pub(crate) fn clean(&self) -> bool {
        !matches!(self, Self::Git { clean: false, .. })
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Digest(d) => ensure!(
                valid_digest(d) && d == &d.to_ascii_lowercase(),
                "expected a lowercase sha256: digest"
            ),
            Self::Git {
                repository,
                revision,
                tree,
                ..
            } => {
                token(repository)?;
                ensure!(
                    revision.len() == tree.len() && [revision, tree].into_iter().all(|s|
                        gitio::is_full_object_id(s) && !s.trim_matches('0').is_empty()),
                    "expected full Git revision and tree IDs"
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Requirement {
    pub expected: Build,
    pub restart: bool,
    /// Exact declaration ID on another selected target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partner: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Instance {
    pub instance: String,
    pub build: Build,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Compatibility {
    pub observation: String,
    pub witness: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Outcome {
    Measured,
    Reported,
    RolledBack,
    Unavailable,
    Unverifiable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub file: String,
    pub requirement: String,
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<Build>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<Instance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_integration: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Fact {
    NotApplicable,
    Required(Requirement),
    Observed(Box<Observation>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    pub series: String,
    pub item: String,
    pub deliverable: String,
    pub destination: String,
    pub at: DateTime<Utc>,
    pub observer: String,
    pub basis: String,
    pub fact: Fact,
}

fn token(value: &str) -> Result<()> {
    ensure!(
        (1..=128).contains(&value.len())
            && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            && value.bytes().any(|b| b.is_ascii_alphanumeric()),
        "expected a logical identifier of 1–128 ASCII letters, digits, dots, underscores or hyphens"
    );
    Ok(())
}

fn evidence_ref(id: &str) -> Result<()> {
    ensure!(
        valid_evidence_id(id) && id.len() <= 128,
        "expected an evidence ID"
    );
    Ok(())
}

impl Submission {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        ensure!(raw.len() <= 4096, "deployment JSON exceeds 4096 bytes");
        let record: Self = serde_json::from_str(raw).context("invalid deployment JSON")?;
        record.validate()?;
        Ok(record)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            series::bare_artifact_kind(&self.series).as_deref() == Some("progress")
                && series::valid_item_id(&self.item),
            "expected a local series filename and item ID"
        );
        for id in [
            &self.destination,
            &self.deliverable,
            &self.observer,
            &self.basis,
        ] {
            token(id)?;
        }
        match &self.fact {
            Fact::NotApplicable => (),
            Fact::Required(r) => {
                r.expected.validate()?;
                ensure!(r.expected.clean(), "expected build must be clean");
                if let Some(id) = &r.partner {
                    evidence_ref(id)?;
                }
            }
            Fact::Observed(o) => {
                ensure!(
                    series::bare_artifact_kind(&o.file).is_some(),
                    "expected a local requirement filename"
                );
                evidence_ref(&o.requirement)?;
                if let Some(id) = &o.resolved {
                    token(id)?;
                }
                if let Some(build) = &o.installed {
                    build.validate()?;
                }
                if let Some(live) = &o.running {
                    token(&live.instance)?;
                    live.build.validate()?;
                }
                if let Some(c) = &o.compatibility {
                    evidence_ref(&c.observation)?;
                    token(&c.witness)?;
                }
                if let Some(id) = &o.after_integration {
                    crate::ids::validate_id_component(id)?;
                }
                ensure!(
                    o.outcome != Outcome::Measured
                        || (o.resolved.is_some() && o.installed.is_some()),
                    "a measurement requires resolved and installed identities"
                );
                ensure!(
                    o.outcome == Outcome::Measured || o.compatibility.is_none(),
                    "compatibility requires a measurement"
                );
            }
        }
        Ok(())
    }

    pub(super) fn references(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.series).chain(match &self.fact {
            Fact::Observed(o) => Some(&o.file),
            _ => None,
        })
    }

    fn check_scope(&self, events: &[JournalEvent]) -> Result<()> {
        ensure!(
            series::replay(events, &self.series).is_some_and(|s| s.item(&self.item).is_some()),
            "missing deployment series or item"
        );
        if let Fact::Observed(o) = &self.fact {
            let requirement = events
                .iter()
                .find(|e| {
                    e.file.as_ref() == Some(&o.file)
                        && e.evidence_id.as_ref() == Some(&o.requirement)
                })
                .and_then(|e| e.deployment.as_deref())
                .context("missing deployment requirement")?;
            let r = &requirement.submission;
            ensure!(
                r.series == self.series
                    && r.item == self.item
                    && r.destination == self.destination
                    && r.deliverable == self.deliverable,
                "deployment scope differs from requirement"
            );
            let Fact::Required(intent) = &r.fact else {
                bail!("observation needs a required deployment")
            };
            ensure!(
                o.after_integration.is_none() || matches!(intent.expected, Build::Git { .. }),
                "an after-integration receipt requires an expected Git build"
            );
            ensure!(
                o.compatibility.is_none() || intent.partner.is_some(),
                "compatibility needs a named partner"
            );
        }
        Ok(())
    }

    pub(super) fn check_write(&self, dir: &Path, events: &[JournalEvent]) -> Result<()> {
        self.check_scope(events)?;
        for file in self.references().collect::<BTreeSet<_>>() {
            verify_file(dir, events, file)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(super) content_digest: String,
    pub submission: Submission,
}

impl Receipt {
    pub(super) fn payload_digest(&self) -> Result<String> {
        Ok(crate::journal_exchange::body_digest(
            &serde_json::to_string(&("deployment", self))?,
        ))
    }

    pub(super) fn valid(&self, event: &JournalEvent) -> bool {
        event
            .file
            .as_deref()
            .is_some_and(|file| series::bare_artifact_kind(file).is_some())
            && valid_digest(&self.content_digest)
            && self.submission.validate().is_ok()
            && serde_json::to_vec(&self.submission).is_ok_and(|v| v.len() <= 4096)
            && event
                .timestamp()
                .is_some_and(|ts| self.submission.at.timestamp() <= ts.timestamp())
    }
}

pub(super) fn check_scopes(events: &[JournalEvent]) -> Result<()> {
    for receipt in events.iter().filter_map(|e| e.deployment.as_ref()) {
        receipt.submission.check_scope(events)?;
    }
    Ok(())
}

pub(crate) fn verify_file(dir: &Path, events: &[JournalEvent], file: &str) -> Result<()> {
    ensure_storage_settled(dir, events, file)?;
    refuse_pending_successor(dir, events, file)?;
    ensure!(
        relocation(events, file).is_none(),
        "relocated deployment reference"
    );
    let handle = open_artifact_body_nofollow(dir, file)?.context("missing deployment artifact")?;
    check_evidence_blocks(&std::io::read_to_string(handle)?, events, file)
}

pub(crate) fn check_history(events: &[JournalEvent]) -> Result<()> {
    check_evidence_keys(events)?;
    relations::check_identities(events.iter())
}

pub(crate) fn describe(event: &JournalEvent, events: &[JournalEvent]) -> Value {
    let withdrawals: Vec<_> = events
        .iter()
        .filter(|e| {
            e.event == "retraction" && e.file == event.file && e.target == event.evidence_id
        })
        .map(|e| json!({"id":e.amendment_id,"at":e.ts,"writer":RecordedIdentity::from(e)}))
        .collect();
    json!({"file":event.file,"evidence_id":event.evidence_id,"recorded_at":event.ts,
        "writer":RecordedIdentity::from(event),"source":event.source,"item_key":event.item_key,
        "deployment":event.deployment.as_ref().map(|r| &r.submission),
        "block_digest":event.digest,"payload_digest":event.evidence_payload_digest,
        "withdrawn":!withdrawals.is_empty(),"withdrawals":withdrawals})
}
