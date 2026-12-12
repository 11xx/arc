//! Compare explicit, independent observations of one ordered composition.
//! A smaller failure says nothing about unobserved subsets or causation.
use super::*;
use crate::commands::gate_reports::{BoundCheck, Expected};

#[derive(Serialize)]
pub(super) struct Report {
    schema: &'static str,
    gate: String,
    check: String,
    declaration: Option<String>,
    binding: &'static str,
    required_by: Node,
    cap: usize,
    comparisons: usize,
    exhausted: bool,
    duplicate_trees: usize,
    grouping: &'static str,
    components: Vec<Node>,
    observations: Vec<Row>,
    smallest_observed_failure: Option<Node>,
    last_comparable_pass: Option<Node>,
    interaction_candidate: bool,
    next_comparison: Option<Node>,
}

#[derive(Serialize, Default)]
struct Row {
    members: Node,
    tree: Option<String>,
    attempt: Option<String>,
    event: Option<String>,
    recorded_ms: Option<i64>,
    signature: Option<String>,
    outcome: &'static str,
    reasons: Vec<&'static str>,
}

impl Report {
    fn record(
        &mut self,
        row: &mut Row,
        evidence: std::result::Result<BoundCheck, &'static str>,
        reference: &mut Option<BoundCheck>,
        obligations: &[Obligation],
    ) -> &'static str {
        let evidence = match evidence {
            Ok(evidence) => evidence,
            Err(reason) => {
                row.reasons.push(reason);
                return match reason {
                    "not-admitted" | "budget-refusal" => reason,
                    _ => "incomparable",
                };
            }
        };
        row.attempt = evidence.attempt.clone();
        row.event = Some(evidence.event.clone());
        row.recorded_ms = Some(evidence.recorded_ms);
        row.signature = evidence.signature().map(str::to_owned);
        if let Some(failure) = reference {
            let (outcome, reasons) = evidence.compare(failure);
            row.reasons = reasons;
            return match outcome {
                "matching-failure-symptom" => "failure",
                "new-failure-candidate" => "pass",
                "changed-failure" => "changed-failure",
                _ => "incomparable",
            };
        }
        let Some(owed) = obligations
            .iter()
            .find(|o| o.gate == self.gate && o.declaration == evidence.declaration)
        else {
            row.reasons.push("declaration-mismatch");
            return "incomparable";
        };
        self.required_by = owed.required_by.clone();
        self.declaration = Some(owed.declaration.clone());
        *reference = Some(evidence);
        "failure"
    }

    fn summarize(&mut self) {
        self.last_comparable_pass = self
            .observations
            .iter()
            .filter(|r| r.outcome == "pass")
            .max_by_key(|r| r.recorded_ms)
            .map(|r| r.members.clone());
        let Some(smallest) = self
            .observations
            .iter()
            .filter(|r| r.outcome == "failure")
            .min_by_key(|r| r.members.len())
        else {
            return;
        };
        self.smallest_observed_failure = Some(smallest.members.clone());
        // Every proper member subset must have a distinct measured input,
        // including the empty set. A prerequisite or joint group leaves a gap.
        let passes = self
            .observations
            .iter()
            .filter(|r| {
                r.outcome == "pass" && r.members.iter().all(|id| smallest.members.contains(id))
            })
            .filter_map(|r| r.tree.as_ref())
            .filter(|tree| Some(*tree) != smallest.tree.as_ref())
            .collect::<BTreeSet<_>>();
        self.interaction_candidate =
            smallest.members.len() > 1 && passes.len() == (1 << smallest.members.len()) - 1;
    }

    pub(super) fn render(&self) {
        println!(
            "{} {} ({}) required by {}. {} of {} comparisons. {}",
            self.gate,
            self.check,
            self.binding,
            self.required_by.join(", "),
            self.comparisons,
            self.cap,
            self.grouping
        );
        for row in &self.observations {
            let label = if row.members.is_empty() {
                "baseline".into()
            } else {
                row.members.join(", ")
            };
            println!("  [{label}] {} {}", row.outcome, row.reasons.join(", "));
        }
        if let Some(group) = &self.smallest_observed_failure {
            println!(
                "Smallest observed failure [{}]. Interaction candidate = {}. Cause unknown.",
                group.join(", "),
                self.interaction_candidate
            );
        }
        if let Some(group) = &self.last_comparable_pass {
            if group.is_empty() {
                println!("Last comparable pass on the baseline");
            } else {
                println!("Last comparable pass [{}]", group.join(", "));
            }
        }
        if let Some(group) = &self.next_comparison {
            if group.is_empty() {
                println!("Next comparison against the baseline");
            } else {
                println!("Next comparison [{}]", group.join(", "));
            }
        }
    }
}

/// Enumerate at most 2^8 sets. Contracted nodes choose inclusion only.
/// Filtering the original order keeps interleaved members in place.
fn controls(plan: &Plan, nodes: &[Node]) -> Vec<Node> {
    let mut sets = vec![vec![]];
    for mask in 1..(1 << nodes.len()) - 1 {
        let selected = |id: &String| {
            nodes
                .iter()
                .enumerate()
                .any(|(i, node)| mask & (1 << i) != 0 && node.contains(id))
        };
        let members = plan.members.iter().filter(|m| selected(&m.change_id));
        if members.clone().all(|m| {
            m.prerequisites
                .iter()
                .all(|p| p.satisfied_by != "landing" || selected(&p.change_id))
        }) {
            sets.push(members.map(|m| m.change_id.clone()).collect());
        }
    }
    sets
}

fn project(
    ctx: &Ctx,
    store: &Store,
    scratch: &Path,
    repo: &Repository,
    args: &LandArgs,
    members: &Node,
) -> Result<std::result::Result<(String, String), &'static str>> {
    let plan = &repo.plan;
    if members.is_empty() {
        return Ok(Ok((
            plan.target_before.clone(),
            gitio::commit_tree(scratch, &plan.target_before)?,
        )));
    }
    if members.len() == plan.members.len() {
        return Ok(match (&repo.tip, &repo.tree) {
            (Some(tip), Some(tree)) => Ok((tip.clone(), tree.clone())),
            _ => Err(if repo.failure.as_ref().is_some_and(|f| f.code == 11) {
                "replay-conflict"
            } else {
                "replay-refused"
            }),
        });
    }
    let planned = match super::plan(
        ctx,
        store,
        members,
        Some(&plan.target_branch),
        args.debt.as_deref(),
        None,
        args.no_trailers,
    )? {
        Ok(planned) => planned,
        Err(_) => return Ok(Err("subset-plan-refused")),
    };
    if planned.plan.target_before != plan.target_before
        || landing_pins(&planned.plan)
            .into_iter()
            .ne(landing_pins(plan)
                .into_iter()
                .filter(|m| members.contains(&m.change_id)))
    {
        bail!("subset pins moved during diagnosis");
    }
    match calculate(
        scratch,
        &planned.plan,
        &planned.projected_trailers,
        None,
        &mut Vec::new(),
        None,
    )? {
        Ok(tip) => Ok(Ok((tip.clone(), gitio::commit_tree(scratch, &tip)?))),
        Err(reason) if reason.code == 11 => Ok(Err("replay-conflict")),
        Err(_) => Ok(Err("replay-refused")),
    }
}

pub(super) fn compare(
    ctx: &Ctx,
    store: &Store,
    scratch: &Path,
    repo: &Repository,
    args: &LandArgs,
    check: &str,
) -> Result<Report> {
    let mut parts = check.splitn(3, ':');
    let (Some(gate), Some(target @ ("cli" | "unit")), Some(name)) =
        (parts.next(), parts.next(), parts.next())
    else {
        bail!("expected GATE:cli:NAME or GATE:unit:NAME");
    };
    anyhow::ensure!(
        !name.is_empty() && !name.chars().any(char::is_control),
        "expected an exact check name"
    );
    let plan = &repo.plan;
    let union = plan
        .gates
        .get(gate)
        .context("gate not required by this plan")?;
    let full: Node = plan.members.iter().map(|m| m.change_id.clone()).collect();
    let (grouping, components, mut controls) = match contracted(plan) {
        Err(cycle) => ("component-cycle", cycle, vec![vec![]]),
        Ok(nodes) if nodes.len() == 1 => ("indivisible", nodes, vec![vec![]]),
        Ok(nodes) => {
            let sets = controls(plan, &nodes);
            ("ordered-components", nodes, sets)
        }
    };
    let mut supplied = BTreeMap::new();
    for (index, arg) in args.evidence.iter().enumerate() {
        let (set, reference) = arg
            .split_once('=')
            .context("expected SET=CHANGE:STORE:RUN:EVENT:PATH")?;
        let ids = match set {
            "full" => full.clone(),
            "base" => vec![],
            _ => {
                let ids: Node = set.split(',').map(str::to_owned).collect();
                anyhow::ensure!(
                    ids.len() < full.len() && ids.iter().all(|id| full.contains(id)),
                    "expected a proper subset of the selected change IDs"
                );
                ids
            }
        };
        anyhow::ensure!(
            supplied.insert(ids, (index, reference)).is_none(),
            "duplicate evidence set"
        );
    }
    controls[1..].sort_by_key(|ids| supplied.get(ids).map_or(usize::MAX, |s| s.0));
    let cap = args
        .max_comparisons
        .context("diagnosis needs a comparison cap")? as usize;
    let mut report = Report {
        schema: "arc-composition-diagnosis/1",
        gate: gate.into(),
        check: format!("{target}:{name}"),
        declaration: None,
        binding: union.binds,
        required_by: union.required_by.clone(),
        cap,
        comparisons: 0,
        exhausted: false,
        duplicate_trees: 0,
        grouping,
        components,
        observations: vec![],
        smallest_observed_failure: None,
        last_comparable_pass: None,
        interaction_candidate: false,
        next_comparison: None,
    };
    let read = store.read()?;
    let mut reference: Option<BoundCheck> = None;
    let mut seen = BTreeSet::new();
    for members in std::iter::once(full.clone()).chain(controls) {
        let is_full = members == full;
        let input = supplied.remove(&members);
        let mut row = Row {
            members,
            ..Default::default()
        };
        row.outcome = if report.comparisons >= cap {
            report.exhausted = true;
            "cap-exhausted"
        } else if !is_full && reference.is_none() {
            "no-comparable-failure"
        } else if input.is_none() && report.next_comparison.is_some() {
            "missing-evidence"
        } else {
            report.comparisons += 1;
            match project(ctx, store, scratch, repo, args, &row.members)? {
                Err(reason) => reason,
                Ok((tip, tree)) => {
                    if !seen.insert(tree.clone()) {
                        report.duplicate_trees += 1;
                    }
                    row.tree = Some(tree.clone());
                    let pins: Vec<_> = landing_pins(plan)
                        .into_iter()
                        .filter(|m| row.members.contains(&m.change_id))
                        .collect();
                    let expected = Expected {
                        gate,
                        target,
                        name,
                        branch: &plan.target_branch,
                        destination: &plan.target_before,
                        tree: &tree,
                        commit: (union.binds == "commit").then_some(&tip),
                        members: &pins,
                        require_attempt: is_full,
                    };
                    if let Some((_, spec)) = input {
                        let evidence = BoundCheck::read(store, &read, &ctx.cwd, spec, &expected);
                        report.record(&mut row, evidence, &mut reference, &repo.obligations)
                    } else {
                        report.next_comparison = Some(row.members.clone());
                        "missing-evidence"
                    }
                }
            }
        };
        report.observations.push(row);
    }
    for (members, _) in supplied {
        report.observations.push(Row {
            members,
            outcome: "illegal-subset",
            ..Default::default()
        });
    }
    report.summarize();
    Ok(report)
}
