//! A ruling covers one owner's share of an exact declared scope. Evidence of
//! work, permission to carry a residual, and discharge have separate lifetimes.
use super::*;
use crate::journal_exchange::body_digest;
use crate::state::DebtStanding;
use serde::Deserialize;

#[derive(Serialize)]
pub(super) struct Obligation {
    project: usize,
    kind: &'static str,
    subject: Value,
    items: Vec<ItemKey>,
    standing: String,
    outstanding: bool,
    exception: Option<String>,
    carried: bool,
    inspect: &'static str,
}

impl Obligation {
    fn new(
        project: usize,
        kind: &'static str,
        subject: Value,
        standing: &str,
        inspect: &'static str,
    ) -> Self {
        Self {
            project,
            kind,
            subject,
            items: Vec::new(),
            standing: standing.to_owned(),
            outstanding: true,
            exception: None,
            carried: false,
            inspect,
        }
    }

    fn allow_carry(mut self) -> Self {
        self.exception = Some(digest(&(
            "exception",
            self.project,
            self.kind,
            &self.subject,
        )));
        self
    }

    fn linked(mut self, linked: &Linked) -> Self {
        self.items = linked.items.iter().map(|(_, key)| key.clone()).collect();
        self
    }
}

fn digest(value: &impl Serialize) -> String {
    body_digest(&serde_json::to_string(value).expect("serializable scope facts"))
}

pub(super) fn worker_deferral(
    report: &mut Report,
    linked: &Linked,
    project: usize,
    dispatch: &str,
    finding: &crate::model::DeferredFinding,
) {
    let change = &report.changes[linked.row];
    let subject = json!({"repository":change["repository"],"change":change["change"],"dispatch":dispatch,
        "finding":finding.id,"severity":finding.severity});
    report.obligations.push(
        Obligation::new(
            project,
            "worker-finding",
            subject,
            "deferred",
            "arc run list",
        )
        .linked(linked)
        .allow_carry(),
    );
}

/// Use the already reduced standing. A discharged obligation can still
/// have an independently deferred finding in either disposition history.
pub(super) fn ledger(report: &mut Report, linked: &Linked, project: usize, state: &ChangeState) {
    let row = &mut report.changes[linked.row];
    row["project"] = json!(project);
    let mut subject = json!({"repository":row["repository"],"change":state.change_id});
    if let Some(d) = &state.debt {
        let mut id = subject.clone();
        id["event"] = json!(d.event_id);
        id["origin"] = json!(d.origin_replica_id);
        id["patchset"] = json!(d.patchset_id);
        id["subject"] = json!(state.debt_subject_patchset().map(|ps| &ps.id));
        id["missing"] = json!(d
            .missing
            .unwrap_or(crate::model::DebtMissing::IndependentReview));
        id["extent"] = json!(d.extent);
        id["importance"] = json!(d.importance);
        let mut debt = Obligation::new(
            project,
            "review-debt",
            id,
            match d.standing {
                DebtStanding::Declared => "declared",
                other => other.label(),
            },
            "arc list --debt",
        )
        .linked(linked)
        .allow_carry();
        debt.outstanding = d.standing != DebtStanding::Discharged;
        debt.subject["discharge"] = json!(d.discharged_by_event_id);
        debt.subject["discharged_by"] = json!(d.discharged_by);
        debt.subject["discharge_extent"] = json!(d.discharge_extent);
        report.obligations.push(debt);
    }
    for (kind, findings, inspect) in [
        ("review-finding", &state.findings, "arc findings"),
        (
            "audit-finding",
            &state.audit_findings,
            "arc findings --audit",
        ),
    ] {
        for f in findings.values() {
            let tips = f.tips();
            let after = f.after_integration_tips();
            let current = if after.is_empty() { &tips } else { &after };
            let status = match current.as_slice() {
                [] => "open".into(),
                [one] => json!(one.status).as_str().unwrap().to_owned(),
                _ => "contested".into(),
            };
            let history = |entries: &[crate::state::DispositionEntry]| {
                entries.iter().map(|e| json!({
                "event":e.event_id,"status":e.status,"origin":e.origin_replica_id,"actor":e.actor,
                "eligible":e.gating_eligible,"home":e.deferral.as_ref().map(|d|&d.home),"supersedes":e.supersedes
            })).collect::<Vec<_>>()
            };
            let mut id = subject.clone();
            id["finding"] = json!(f.id);
            id["origin_event"] = json!(f.origin_event);
            id["patchset"] = json!(f.patchset_id);
            id["severity"] = json!(f.severity);
            id["tips"] = json!(current.iter().map(|e| &e.event_id).collect::<Vec<_>>());
            id["dispositions"] = json!(history(&f.dispositions));
            id["after_integration"] = json!(history(&f.after_integration));
            let mut finding = Obligation::new(project, kind, id, &status, inspect).linked(linked);
            if let Some((_, deferral)) = f.current_deferral() {
                finding.subject["home"] = json!(deferral.home);
                finding = finding.allow_carry();
            } else {
                finding.outstanding = !f.currently_released() || status == "deferred";
            }
            report.obligations.push(finding);
        }
    }
    if state
        .closure
        .as_ref()
        .is_none_or(|c| c.outcome != Closure::Integrated)
    {
        subject["stage"] = json!(state.closure.as_ref().map(|c| c.outcome));
        report.obligations.push(
            Obligation::new(project, "delivery", subject, "not-integrated", "arc show")
                .linked(linked),
        );
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    settlement: Judgment,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Judgment {
    basis: String,
    project: usize,
    verdict: Verdict,
    carry: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Verdict {
    Accept,
    Acknowledge,
    Reject,
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

fn parse(text: &str) -> Option<Judgment> {
    if text.len() > 65536 {
        return None;
    }
    let mut j = serde_json::from_str::<Document>(text).ok()?.settlement;
    j.carry.sort();
    (valid_id(&j.basis)
        && j.carry.iter().all(|id| valid_id(id))
        && !j.carry.windows(2).any(|pair| pair[0] == pair[1])
        && (j.verdict == Verdict::Accept || j.carry.is_empty()))
    .then_some(j)
}

struct Ruling {
    status: &'static str,
    carry: Vec<String>,
}

fn ruling(report: &mut Report, project: usize, p: &Project, basis: &str) -> Ruling {
    let mut current: Option<Judgment> = None;
    let mut conflict = false;
    let mut unresolved = false;
    let mut status = "missing";
    if let Ok(events) = p.events() {
        for reference in journal::relations::settlement_references(
            &p.dir,
            events,
            report.root["file"].as_str().unwrap(),
        ) {
            let mut row = reference.history;
            row["project"] = json!(project);
            let judgment = reference.content.as_deref().and_then(parse);
            row["judgment"] = json!(judgment);
            let standing = if row["retracted"] == true && row["verified_reference"] == true {
                "withdrawn"
            } else if !row["error"].is_null() {
                unresolved = true;
                "unconfirmed"
            } else if let Some(j) = judgment {
                if j.basis != basis || j.project != project {
                    "stale"
                } else if j.carry.iter().any(|id| {
                    !report
                        .obligations
                        .iter()
                        .any(|o| o.project == project && o.exception.as_ref() == Some(id))
                }) {
                    "stale-exception"
                } else {
                    conflict |= current.as_ref().is_some_and(|old| old != &j);
                    current = Some(j);
                    "standing"
                }
            } else {
                unresolved = true;
                "invalid"
            };
            if standing.starts_with("stale") {
                status = "stale";
            }
            row["standing"] = json!(standing);
            report.judgments.push(row);
        }
    }
    let mut carry = Vec::new();
    if conflict {
        status = "conflicting";
    } else if unresolved {
        status = "unconfirmed";
    } else if let Some(j) = current {
        status = match j.verdict {
            Verdict::Accept => "accepted",
            Verdict::Acknowledge => "acknowledged",
            Verdict::Reject => "rejected",
        };
        carry = j.carry;
    }
    Ruling { status, carry }
}

// The digest covers intent and the exact declared targets. A later measurement
// or a debt discharge changes the evidence, not the decision it is evidence for.
fn basis(report: &Report) -> String {
    let changes: Vec<_> = report
        .changes
        .iter()
        .map(|c| {
            json!([
                c["repository"],
                c["change"],
                c["patchset"],
                c["closure_event"],
                c["integration"]["integrated_commit"],
                c["brief"],
                c["guard_history"],
                c["operator_corrections"]
            ])
        })
        .collect();
    let targets: Vec<_> = report
        .deployments
        .iter()
        .map(|d| {
            let declaration = d["history"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["evidence_id"] == d["declaration"]);
            json!([d["target"], declaration])
        })
        .collect();
    digest(&(
        SETTLEMENT_SCHEMA,
        &report.root,
        &report.projects,
        &report.series,
        &report.items,
        changes,
        targets,
    ))
}

fn required(report: &mut Report) {
    let obligations = &mut report.obligations;
    let mut sources: BTreeMap<(usize, String), Obligation> = BTreeMap::new();
    for row in &report.items {
        let key = &row["key"];
        let owner = key["project"].as_u64().unwrap() as usize;
        let mut item = |kind, standing, inspect, carry| {
            let o = Obligation::new(owner, kind, key.clone(), standing, inspect);
            obligations.push(if carry { o.allow_carry() } else { o });
        };
        if row["state"] == "dropped" {
            item("exclusion", "dropped", "arc progress", true);
        }
        if row["state"] == "transferred" && row["destination"].is_null() {
            item("handoff", "unconfirmed", "arc progress", false);
        }
        if row["state"] == "split" && row["split_into"].as_array().is_none_or(Vec::is_empty) {
            item("split", "missing parts", "arc progress", false);
        }
        if !row["waits_on"].is_null() && row["waits_on"]["facts"]["state"] != "answered" {
            item("question", "unsettled", "arc journal discussion", false);
        }
        if row["standing"] == true {
            if row["link"].is_null() {
                if row["state"] != "done" || row["resolution"].is_null() {
                    item(
                        "work",
                        "no linked change or durable resolution",
                        "arc progress",
                        false,
                    );
                }
            } else if row["proof"]["status"] != "proved" {
                let optional = row["proof_required"] == false
                    && matches!(
                        row["proof"]["reason"].as_str(),
                        Some("no covering probe" | "no bound brief" | "no probes on bound brief")
                    );
                item(
                    "proof",
                    if optional { "unmapped" } else { "unproved" },
                    "arc show",
                    optional,
                );
            }
            if row["deployment_applicability"] == "unknown" {
                item(
                    "deployment",
                    "applicability unknown",
                    "arc guide settlement",
                    false,
                );
            }
        }
        let source = &row["source"];
        if let (Some(project), Some(file)) = (source["project"].as_u64(), source["file"].as_str()) {
            if source["consumed"] == false {
                let project = project as usize;
                sources
                    .entry((project, file.into()))
                    .or_insert_with(|| {
                        Obligation::new(
                            project,
                            "source",
                            source.clone(),
                            "open",
                            "arc journal show",
                        )
                        .allow_carry()
                    })
                    .items
                    .push(ItemKey {
                        project: owner,
                        series: key["series"].as_str().unwrap().into(),
                        item: key["item"].as_str().unwrap().into(),
                    });
            }
        }
    }
    obligations.extend(sources.into_values());
    for wave in report.root["waves"].as_array().into_iter().flatten() {
        if wave["gated"] == true
            && !wave["after_question"].is_null()
            && wave["after_question"]["facts"]["state"] != "answered"
        {
            obligations.push(Obligation::new(
                0,
                "wave",
                wave.clone(),
                "unsettled",
                "arc milestone",
            ));
        }
    }
    for change in &report.changes {
        let project = change["project"].as_u64().unwrap_or_default() as usize;
        let subject = json!({"repository":change["repository"],"change":change["change"]});
        if change["closure"] == "integrated"
            && (change["integration"]["reachable"] != true
                || change["integration"]["kind"] != "guarded"
                || change["patchset"]["role"] != "shipped"
                || !matches!(
                    change["gate_basis"]["status"].as_str(),
                    Some("empty" | "recorded")
                ))
        {
            obligations.push(Obligation::new(
                project,
                "integration",
                subject.clone(),
                "unconfirmed",
                "arc show",
            ));
        }
        for receipt in change["after_integration"].as_array().into_iter().flatten() {
            if receipt["result"] != "pass" && receipt["set_aside"] == false {
                obligations.push(Obligation::new(
                    project,
                    "after-integration",
                    json!({"change":subject,"event":receipt["event_id"]}),
                    receipt["result"].as_str().unwrap_or("unknown"),
                    "arc show",
                ));
            }
        }
    }
    for d in &report.deployments {
        let project = d["target"]["key"]["project"].as_u64().unwrap() as usize;
        let status = d["status"].as_str().expect("deployment status");
        if !matches!(status, "observed" | "not-applicable") {
            obligations.push(Obligation::new(
                project,
                "deployment",
                d["target"].clone(),
                status,
                "arc guide settlement",
            ));
        }
        let Some(pair) = d["compatibility"].as_str() else {
            continue;
        };
        let mut compatibility = Obligation::new(
            project,
            "compatibility",
            d["target"].clone(),
            pair,
            "arc guide settlement",
        );
        compatibility.outstanding = pair != "witnessed";
        // A confirmed local installation can await a named partner. The
        // transition itself still requires its own joint observation.
        if project == 0 && status == "observed" {
            let partner = d["history"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["evidence_id"] == d["declaration"])
                .and_then(|r| r["deployment"]["fact"]["required"]["partner"].as_str());
            if let Some(peer) = partner.and_then(|id| {
                report.deployments.iter().find(|other| {
                    other["declaration"] == id && other["target"]["key"]["project"] != 0
                })
            }) {
                if pair != "ambiguous-partner" {
                    compatibility.subject["partner"] = peer["target"].clone();
                    compatibility = compatibility.allow_carry();
                }
            }
        }
        obligations.push(compatibility);
    }
    if report.items.is_empty() {
        obligations.push(Obligation::new(
            0,
            "scope",
            report.root.clone(),
            "empty",
            "arc progress",
        ));
    }
}

// Preserve the exact base body across appended evidence and withdrawals.
// The selected item projection binds the journal operations that define work.
fn intent_revision(p: &Project, events: &[JournalEvent], file: &str) -> Result<String> {
    let held: Vec<_> = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file))
        .cloned()
        .collect();
    let origins: Vec<_> = held
        .iter()
        .filter(|e| e.event == "note" && e.known())
        .collect();
    ensure!(origins.len() == 1, "missing or ambiguous scope origin");
    let (_, handle) = p.storage(file)?;
    let body = std::io::read_to_string(handle)?;
    let sections = crate::journal_exchange::sections(&body, &held)?;
    Ok(digest(&(origins[0], &body[..sections[0].end])))
}

// Advisory claims have their own time boundary and never enter the mandate.
fn claims(projects: &[Project], report: &mut Report) {
    let now = chrono::Utc::now();
    let mut lanes = BTreeMap::new();
    for item in &mut report.items {
        if item["state"] != "open" || !item["link"].is_null() {
            continue;
        }
        let project = item["key"]["project"].as_u64().unwrap() as usize;
        let live = lanes.entry(project).or_insert_with(|| {
            projects[project]
                .events()
                .map(|events| journal::live_lanes_in(events, now))
                .unwrap_or_default()
        });
        let mut owners = Vec::new();
        for lane in live {
            if lane
                .item
                .as_ref()
                .is_some_and(|i| item["key"]["series"] == i.file && item["key"]["item"] == i.item)
            {
                owners.push(json!({
                    "lane": lane.topic, "owner": lane.owner.to_string(),
                    "at": lane.opened_at, "expires_at": lane.expires_at()
                }));
            }
        }
        let source = &item["source"];
        if source["storage"] == "live" && source["consumed"] == false {
            let owner = source["project"].as_u64().unwrap() as usize;
            let file = source["file"].as_str().unwrap();
            if let Some(active) = projects[owner]
                .events()
                .ok()
                .and_then(|events| journal::active_artifact_claim(events, file, now))
            {
                owners.push(json!({"source":file,"owner":active.owner,"at":active.at,"expires_at":active.expires_at}));
            }
        }
        item["claims"] = json!(owners);
    }
}

pub(super) fn project(projects: &[Project], report: &mut Report, mut uncertain: bool) {
    required(report);
    for (id, p) in projects.iter().enumerate() {
        let selected = &mut report.projects[id];
        let items: Vec<_> = report
            .items
            .iter()
            .filter(|i| {
                i["key"]["project"] == id
                    || i["link"]["project"] == id
                    || i["source"]["project"] == id
            })
            .map(|i| &i["key"])
            .collect();
        selected["items"] = json!(items);
        if id != 0 {
            report.obligations.push(
                Obligation::new(
                    0,
                    "handoff",
                    json!({"project":id,"items":items}),
                    "unconfirmed",
                    "arc guide settlement",
                )
                .allow_carry(),
            );
        }
        if let Ok(events) = p.events() {
            let mut files: BTreeSet<_> = report
                .series
                .iter()
                .filter(|s| s["project"] == id)
                .filter_map(|s| s["file"].as_str())
                .collect();
            if id == 0 {
                files.insert(report.root["file"].as_str().unwrap());
            }
            let mut revisions = BTreeMap::new();
            for file in files {
                match intent_revision(p, events, file) {
                    Ok(digest) => {
                        revisions.insert(file, digest);
                    }
                    Err(_) => {
                        uncertain = true;
                        report.unknowns.push(json!({"subject":{"project":id,"file":file},"reason":"scope revision unavailable"}));
                    }
                }
            }
            selected["intent_revision"] = json!(revisions);
        }
    }
    let basis = basis(report);
    claims(projects, report);
    let mut accepted = true;
    let mut local = true;
    let mut whole = true;
    for (id, p) in projects.iter().enumerate() {
        let ruling = ruling(report, id, p, &basis);
        report.projects[id]["judgment"] = json!(ruling.status);
        let authority: Vec<_> = report
            .judgments
            .iter()
            .filter(|j| j["project"] == id && j["standing"] == "standing")
            .map(|j| {
                json!({
                    "evidence_id": j["evidence_id"], "authority": j["authority"],
                    "author": j["author"], "represented": j["represented"]
                })
            })
            .collect();
        report.projects[id]["authority"] = json!(authority);
        if id == 0 {
            report.coverage_judgment = ruling.status;
        }
        let stable = p.events().is_ok()
            && p.revision()
                .is_ok_and(|stamp| Some(&stamp) == p.stamp.get());
        report.projects[id]["journal_revision"] = json!(p.stamp.get().map(|(bytes,time)|
            json!({"bytes":bytes,"modified":chrono::DateTime::<chrono::Utc>::from(*time)})));
        report.projects[id]["stable"] = json!(stable);
        if !stable {
            if p.events().is_ok() {
                report.gap(json!({"project":id}), "journal changed during settlement");
            } else if !uncertain {
                report.gap(json!({"project":id}), "owner journal unavailable");
            }
            uncertain = true;
        }
        for o in &mut report.obligations {
            if o.project == id
                && o.outstanding
                && o.exception
                    .as_ref()
                    .is_some_and(|e| ruling.carry.contains(e))
            {
                o.carried = true;
                if o.kind == "exclusion" {
                    o.outstanding = false;
                }
            }
        }
        let agreed = ruling.status == "accepted";
        let ready = agreed
            && !report.obligations.iter().any(|o| {
                o.project == id
                    && o.outstanding
                    && !o.carried
                    && !(o.kind == "handoff" && o.exception.is_some())
            });
        accepted &= agreed;
        whole &= ready
            && !report
                .obligations
                .iter()
                .any(|o| o.project == id && o.kind == "compatibility" && o.outstanding);
        if id == 0 {
            local = ready;
        } else {
            let ack = agreed || ruling.status == "acknowledged";
            let handoff = report
                .obligations
                .iter_mut()
                .find(|o| {
                    o.kind == "handoff" && o.subject["project"] == id && o.exception.is_some()
                })
                .unwrap();
            handoff.standing = if ack { "acknowledged" } else { "unconfirmed" }.into();
            handoff.outstanding = !ready;
            handoff.carried &= ack && !ready;
            local &= ready || handoff.carried;
        }
    }
    let carried = report
        .obligations
        .iter()
        .filter(|o| o.carried && o.kind != "exclusion");
    let local_residual = carried.clone().any(|o| o.project == 0);
    let residual_count = carried.count();
    let result = |ready: bool, residual: bool| {
        if !ready || uncertain {
            "open"
        } else if residual {
            "ready-with-carry"
        } else {
            "ready"
        }
    };
    report.conclusion = json!({
        "basis":basis,
        "local":result(local,local_residual),
        "whole":result(whole,residual_count>0),
        "complete":whole && !uncertain && residual_count==0,
        "all_accepted":accepted,
        "authority":report.projects[0]["authority"],
        "unknowns":report.unknowns.len(),
        "pending_projects":report.projects.iter().filter(|p|p["judgment"]!="accepted").map(|p|&p["project"]).collect::<Vec<_>>(),
        "stale_judgments":report.judgments.iter().filter(|j| matches!(j["standing"].as_str(),Some("stale"|"stale-exception"))).count(),
        "outstanding":report.obligations.iter().filter(|o|o.outstanding).count(),
        "carried":residual_count
    });
}
