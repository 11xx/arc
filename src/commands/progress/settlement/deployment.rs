//! Only explicit declarations and their own measurements can cover a target.
//! Preserve withdrawn records in time order so a withdrawal cannot expose an
//! older success as the current observation.
use super::*;
use journal::deployment::{self, Build, Fact, Observation, Outcome, Requirement, Submission};

struct Record<'a> {
    id: &'a str,
    file: &'a str,
    data: &'a Submission,
    history: Value,
    verified: bool,
}

impl Record<'_> {
    fn withdrawn(&self) -> bool {
        self.history["withdrawn"] == true
    }
}

#[derive(Ord, PartialOrd, Eq, PartialEq, Serialize)]
struct Target<'a> {
    key: ItemKey,
    deliverable: &'a str,
    destination: &'a str,
}

struct Reading<'a> {
    declaration: Option<&'a Record<'a>>,
    observation: Option<&'a Record<'a>>,
    status: &'static str,
}

impl<'a> Reading<'a> {
    fn reduce(records: &'a [Record<'a>], link: &Value, changes: &[Value]) -> Self {
        let mut declarations = records
            .iter()
            .rev()
            .filter(|r| !matches!(r.data.fact, Fact::Observed(_)));
        let mut observations = records
            .iter()
            .rev()
            .filter(|r| matches!(r.data.fact, Fact::Observed(_)));
        let declaration = declarations.next();
        let observation = observations.next();
        let tied_declarations = declaration
            .zip(declarations.next())
            .is_some_and(|(a, b)| a.data.at == b.data.at);
        let tied_observations = observation
            .zip(observations.next())
            .is_some_and(|(a, b)| a.data.at == b.data.at);
        let status = if records.iter().any(|r| !r.verified) {
            "unverifiable"
        } else if let Some(d) = declaration {
            if tied_declarations {
                "conflicting-declarations"
            } else if d.withdrawn() {
                "declaration-withdrawn"
            } else if let Fact::Required(req) = &d.data.fact {
                match observation {
                    None => "missing",
                    Some(_) if tied_observations => "ambiguous-observation-order",
                    Some(o) if o.withdrawn() => "observation-withdrawn",
                    Some(o) => {
                        let Fact::Observed(actual) = &o.data.fact else {
                            unreachable!()
                        };
                        if actual.requirement != d.id
                            || actual.file != d.file
                            || o.data.at < d.data.at
                        {
                            "outdated"
                        } else {
                            compare(req, actual, d.data.destination.as_str(), link, changes)
                        }
                    }
                }
            } else {
                "not-applicable"
            }
        } else {
            "missing-declaration"
        };
        Self {
            declaration: declaration.filter(|_| !tied_declarations),
            observation: observation.filter(|_| !tied_observations),
            status,
        }
    }

    fn compatibility(&self, readings: &[Self]) -> Option<&'static str> {
        let Fact::Required(req) = &self.declaration?.data.fact else {
            return None;
        };
        let partner = req.partner.as_deref()?;
        let mut candidates = readings
            .iter()
            .filter(|r| r.declaration.is_some_and(|d| d.id == partner));
        let Some(peer) = candidates.next() else {
            return Some("partner-unavailable");
        };
        if candidates.next().is_some() || std::ptr::eq(peer, self) {
            return Some("ambiguous-partner");
        }
        if peer.status != "observed" || self.status != "observed" {
            return Some("unconfirmed-pair");
        }
        let observed = self.observation?;
        let Fact::Observed(actual) = &observed.data.fact else {
            return None;
        };
        Some(match &actual.compatibility {
            None => "missing-compatibility",
            Some(c)
                if peer
                    .observation
                    .is_some_and(|o| o.id == c.observation && o.data.at <= observed.data.at) =>
            {
                "witnessed"
            }
            Some(_) => "outdated-compatibility",
        })
    }
}

fn compare(
    req: &Requirement,
    actual: &Observation,
    destination: &str,
    link: &Value,
    changes: &[Value],
) -> &'static str {
    match actual.outcome {
        Outcome::Unavailable => return "unavailable",
        Outcome::Unverifiable => return "unverifiable",
        Outcome::Reported => return "self-reported",
        Outcome::RolledBack => return "rolled-back",
        Outcome::Measured => (),
    }
    if actual.resolved.as_deref() != Some(destination) {
        return "wrong-destination";
    }
    if actual.installed.as_ref().is_some_and(|b| !b.clean()) {
        return "dirty-installation";
    }
    if actual.installed.as_ref() != Some(&req.expected) {
        return "different-installation";
    }
    if let Some(live) = &actual.running {
        if !live.build.clean() {
            return "dirty-instance";
        }
        if live.build != req.expected {
            return "stale-instance";
        }
    } else if req.restart {
        return "missing-instance";
    }
    if let Some(id) = &actual.after_integration {
        let Build::Git {
            repository,
            revision,
            tree,
            ..
        } = &req.expected
        else {
            return "unverifiable-receipt";
        };
        let receipt = changes
            .iter()
            .find(|c| {
                c["repository"] == *repository
                    && c["repository"] == link["repository"]
                    && c["change"] == link["change"]
            })
            .and_then(|c| c["after_integration"].as_array())
            .and_then(|rows| rows.iter().find(|r| r["event_id"] == *id));
        if !receipt.is_some_and(|r| {
            r["set_aside"] == false
                && r["revision"] == *revision
                && r["tree"] == *tree
                && r["result"] == "pass"
        }) {
            return "unverifiable-receipt";
        }
    }
    "observed"
}

pub(super) fn project(
    projects: &[Project],
    selected: &BTreeMap<ItemKey, usize>,
    report: &mut Report,
) {
    let mut groups: BTreeMap<Target<'_>, Vec<Record<'_>>> = BTreeMap::new();
    for project in selected.keys().map(|k| k.project).collect::<BTreeSet<_>>() {
        let p = &projects[project];
        let Ok(events) = p.events() else { continue };
        let identities = OnceCell::new();
        let mut verified = BTreeMap::new();
        for event in events {
            let Some(receipt) = &event.deployment else {
                continue;
            };
            let data = &receipt.submission;
            let key = ItemKey {
                project,
                series: data.series.clone(),
                item: data.item.clone(),
            };
            let Some(&index) = selected.get(&key) else {
                continue;
            };
            let file = event.file.as_deref().expect("validated evidence");
            let id = event.evidence_id.as_deref().expect("validated evidence");
            let mut history = deployment::describe(event, events);
            let result = identities
                .get_or_init(|| {
                    deployment::check_history(events)
                        .map_err(|_| "ambiguous or unbound evidence history".to_string())
                })
                .clone()
                .and_then(|()| {
                    [data.series.as_str(), file]
                        .into_iter()
                        .try_for_each(|name| {
                            verified
                                .entry(name)
                                .or_insert_with(|| {
                                    deployment::verify_file(&p.dir, events, name).map_err(|_| {
                                        format!("{name}: missing or inconsistent evidence")
                                    })
                                })
                                .clone()
                        })
                });
            if let Err(error) = &result {
                history["error"] = json!(error);
            }
            let target = Target {
                key,
                deliverable: &data.deliverable,
                destination: &data.destination,
            };
            groups.entry(target).or_default().push(Record {
                id,
                file,
                data,
                history,
                verified: result.is_ok(),
            });
            report.items[index]["deployment_applicability"] = json!("see-targets");
        }
    }
    for records in groups.values_mut() {
        records.sort_by_key(|r| (r.data.at, r.id));
    }
    let readings: Vec<_> = groups
        .iter()
        .map(|(target, records)| {
            let link = &report.items[selected[&target.key]]["link"];
            Reading::reduce(records, link, &report.changes)
        })
        .collect();
    for ((target, records), reading) in groups.iter().zip(&readings) {
        let compatibility = reading.compatibility(&readings);
        let status = reading.status;
        if !matches!(status, "observed" | "not-applicable") {
            report.gap(target, status);
        }
        if let Some(gap) = compatibility.filter(|s| *s != "witnessed") {
            report.gap(target, gap);
        }
        let history: Vec<_> = records
            .iter()
            .map(|r| {
                let mut row = r.history.clone();
                let latest = match r.data.fact {
                    Fact::Observed(_) => reading.observation,
                    _ => reading.declaration,
                };
                row["superseded"] = json!(latest.map(|current| r.data.at < current.data.at));
                row
            })
            .collect();
        report.deployments.push(json!({"target":target,"status":status,"compatibility":compatibility,
            "declaration":reading.declaration.map(|r| r.id),"observation":reading.observation.map(|r| r.id),
            "history":history}));
    }
}
