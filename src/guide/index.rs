//! Index the compiled guide by semantic topic and topic family.

use std::borrow::Cow;

struct TopicSpec {
    name: &'static str,
    family: &'static str,
    title: &'static str,
    text: &'static str,
}

const TOPICS: &[TopicSpec] = &[
    TopicSpec {
        name: "overview",
        family: "overview",
        title: "Arc and Git ownership",
        text: include_str!("topics/overview.md"),
    },
    TopicSpec {
        name: "identity-basics",
        family: "identity",
        title: "Attribution and model evidence",
        text: include_str!("topics/identity-basics.md"),
    },
    TopicSpec {
        name: "identity-events",
        family: "identity",
        title: "Event ordering, cursors and read-only commands",
        text: include_str!("topics/identity-events.md"),
    },
    TopicSpec {
        name: "identity-sessions",
        family: "identity",
        title: "Harness and session detection",
        text: include_str!("topics/identity-sessions.md"),
    },
    TopicSpec {
        name: "workspace",
        family: "workspace",
        title: "Workspace orientation",
        text: include_str!("topics/workspace.md"),
    },
    TopicSpec {
        name: "orient",
        family: "orient",
        title: "Project orientation, onboarding and plans",
        text: include_str!("topics/orient.md"),
    },
    TopicSpec {
        name: "orient-delta",
        family: "orient",
        title: "Subject-only startup and private delta comparisons",
        text: include_str!("topics/orient-delta.md"),
    },
    TopicSpec {
        name: "journal-lookup",
        family: "journal",
        title: "Artifact lookup, archival and lifecycle",
        text: include_str!("topics/journal-lookup.md"),
    },
    TopicSpec {
        name: "journal-queues",
        family: "journal",
        title: "Project queues, explain and stats",
        text: include_str!("topics/journal-queues.md"),
    },
    TopicSpec {
        name: "sandbox",
        family: "sandbox",
        title: "Destructive rehearsals",
        text: include_str!("topics/sandbox.md"),
    },
    TopicSpec {
        name: "questions",
        family: "questions",
        title: "Discussions, questions and decisions",
        text: include_str!("topics/questions.md"),
    },
    TopicSpec {
        name: "journal-sources",
        family: "journal",
        title: "Journal recording and intake sources",
        text: include_str!("topics/journal-sources.md"),
    },
    TopicSpec {
        name: "change-commands",
        family: "change",
        title: "Change lifecycle commands",
        text: include_str!("topics/change-commands.md"),
    },
    TopicSpec {
        name: "change-bundles",
        family: "change",
        title: "History export, objects and custody",
        text: include_str!("topics/change-bundles.md"),
    },
    TopicSpec {
        name: "change-gates",
        family: "change",
        title: "Gate execution and atomic review input",
        text: include_str!("topics/change-gates.md"),
    },
    TopicSpec {
        name: "probes",
        family: "probes",
        title: "Acceptance probes and brief bases",
        text: include_str!("topics/probes.md"),
    },
    TopicSpec {
        name: "change-integration",
        family: "change",
        title: "Replay, integration shapes and shipped evidence",
        text: include_str!("topics/change-integration.md"),
    },
    TopicSpec {
        name: "change-replay",
        family: "change",
        title: "Asserted integration and closed-change evidence",
        text: include_str!("topics/change-replay.md"),
    },
    TopicSpec {
        name: "change-landing",
        family: "change",
        title: "Landings and must-land-together relations",
        text: include_str!("topics/change-landing.md"),
    },
    TopicSpec {
        name: "change-landing-cross-repo",
        family: "change",
        title: "Cross-repository landings and correspondence",
        text: include_str!("topics/change-landing-cross-repo.md"),
    },
    TopicSpec {
        name: "cleanup",
        family: "cleanup",
        title: "Integration cleanup and retained checkouts",
        text: include_str!("topics/cleanup.md"),
    },
    TopicSpec {
        name: "change-finalization",
        family: "change",
        title: "Retention, checkouts and release copy",
        text: include_str!("topics/change-finalization.md"),
    },
    TopicSpec {
        name: "delivery",
        family: "delivery",
        title: "Preparing delivered changes",
        text: include_str!("topics/delivery.md"),
    },
    TopicSpec {
        name: "replicas",
        family: "replicas",
        title: "Replica pairing, authority and publication",
        text: include_str!("topics/replicas.md"),
    },
    TopicSpec {
        name: "replica-provisional",
        family: "replicas",
        title: "Provisional preparation and settlement",
        text: include_str!("topics/replica-provisional.md"),
    },
    TopicSpec {
        name: "journal-exchange",
        family: "journal",
        title: "Journal artifact bundles and exchange",
        text: include_str!("topics/journal-exchange.md"),
    },
    TopicSpec {
        name: "journal-records",
        family: "journal",
        title: "Keeping facts during work",
        text: include_str!("topics/journal-records.md"),
    },
    TopicSpec {
        name: "journal-references",
        family: "journal",
        title: "Pinned references, living documents and published pages",
        text: include_str!("topics/journal-references.md"),
    },
    TopicSpec {
        name: "journal-workbenches",
        family: "journal",
        title: "Workbenches for working material",
        text: include_str!("topics/journal-workbenches.md"),
    },
    TopicSpec {
        name: "ending",
        family: "ending",
        title: "Session endings and global memory",
        text: include_str!("topics/ending.md"),
    },
    TopicSpec {
        name: "profiles",
        family: "profiles",
        title: "Change profiles",
        text: include_str!("topics/profiles.md"),
    },
    TopicSpec {
        name: "forge-delivery",
        family: "forge",
        title: "Forge identity, delivery and disclosure",
        text: include_str!("topics/forge-delivery.md"),
    },
    TopicSpec {
        name: "forge-observations",
        family: "forge",
        title: "Observations, custody and evidence origins",
        text: include_str!("topics/forge-observations.md"),
    },
    TopicSpec {
        name: "debt-review",
        family: "debt",
        title: "Review authority, independence and policy",
        text: include_str!("topics/debt-review.md"),
    },
    TopicSpec {
        name: "debt-policy",
        family: "debt",
        title: "Danger paths, policy layering and receiver authority",
        text: include_str!("topics/debt-policy.md"),
    },
    TopicSpec {
        name: "debt-obligations",
        family: "debt",
        title: "Debt declarations, coverage and corroboration",
        text: include_str!("topics/debt-obligations.md"),
    },
    TopicSpec {
        name: "debt-recovery",
        family: "debt",
        title: "Owed work, audits and findings after integration",
        text: include_str!("topics/debt-recovery.md"),
    },
    TopicSpec {
        name: "debt-clearance",
        family: "debt",
        title: "Dated ladder capability and clearance",
        text: include_str!("topics/debt-clearance.md"),
    },
    TopicSpec {
        name: "repair",
        family: "repair",
        title: "Finding repair and bounded rounds",
        text: include_str!("topics/repair.md"),
    },
    TopicSpec {
        name: "repair-receipts",
        family: "repair",
        title: "Scope drift, identical replay, external refusals and receipts",
        text: include_str!("topics/repair-receipts.md"),
    },
    TopicSpec {
        name: "contributions",
        family: "contributions",
        title: "Contribution roles and canonical Git trailers",
        text: include_str!("topics/contributions.md"),
    },
    TopicSpec {
        name: "rewrites-operations",
        family: "rewrites",
        title: "Signing, trailer edits and tags",
        text: include_str!("topics/rewrites-operations.md"),
    },
    TopicSpec {
        name: "rewrites-evidence",
        family: "rewrites",
        title: "Recorded revisions and atomic rewrite maps",
        text: include_str!("topics/rewrites-evidence.md"),
    },
    TopicSpec {
        name: "history",
        family: "history",
        title: "The history model",
        text: include_str!("topics/history.md"),
    },
    TopicSpec {
        name: "candidates",
        family: "candidates",
        title: "Registration, received evidence, selection and promotion",
        text: include_str!("topics/candidates.md"),
    },
    TopicSpec {
        name: "context",
        family: "context",
        title: "Reads, declarations and provenance",
        text: include_str!("topics/context.md"),
    },
    TopicSpec {
        name: "rules-claims",
        family: "rules",
        title: "Concurrent claims, lanes and recovery",
        text: include_str!("topics/rules-claims.md"),
    },
    TopicSpec {
        name: "rules-evidence",
        family: "rules",
        title: "Trees, attribution and acceptance evidence",
        text: include_str!("topics/rules-evidence.md"),
    },
    TopicSpec {
        name: "rules-journal",
        family: "rules",
        title: "Journal ownership, events and spool safety",
        text: include_str!("topics/rules-journal.md"),
    },
    TopicSpec {
        name: "rules-runs",
        family: "rules",
        title: "Dispatches, executor bindings and native children",
        text: include_str!("topics/rules-runs.md"),
    },
    TopicSpec {
        name: "cost-measurement",
        family: "cost",
        title: "Selection, measurement and pricing",
        text: include_str!("topics/cost-measurement.md"),
    },
    TopicSpec {
        name: "cost-accounting",
        family: "cost",
        title: "Counters, coverage and accounting bases",
        text: include_str!("topics/cost-accounting.md"),
    },
    TopicSpec {
        name: "cost-spans",
        family: "cost",
        title: "Session spans, allocation and estimates",
        text: include_str!("topics/cost-spans.md"),
    },
    TopicSpec {
        name: "cost-identity",
        family: "cost",
        title: "Lineage, participants, liveness and child families",
        text: include_str!("topics/cost-identity.md"),
    },
    TopicSpec {
        name: "cost-selection",
        family: "cost",
        title: "Range and footprint selection",
        text: include_str!("topics/cost-selection.md"),
    },
    TopicSpec {
        name: "cost-retention",
        family: "cost",
        title: "Retained usage facts",
        text: include_str!("topics/cost-retention.md"),
    },
    TopicSpec {
        name: "cost-commits",
        family: "cost",
        title: "Commit accounting and Git notes",
        text: include_str!("topics/cost-commits.md"),
    },
    TopicSpec {
        name: "cost-evidence",
        family: "cost",
        title: "Portable attribution evidence",
        text: include_str!("topics/cost-evidence.md"),
    },
    TopicSpec {
        name: "rules-rounds",
        family: "rules",
        title: "Round endings and execution roles",
        text: include_str!("topics/rules-rounds.md"),
    },
    TopicSpec {
        name: "exit-codes",
        family: "exit-codes",
        title: "Exit codes and blocker precedence",
        text: include_str!("topics/exit-codes.md"),
    },
    TopicSpec {
        name: "files",
        family: "files",
        title: "Configuration, build storage and retention",
        text: include_str!("topics/files.md"),
    },
    TopicSpec {
        name: "gates",
        family: "gates",
        title: "Gate declarations and budgets",
        text: include_str!("topics/gates.md"),
    },
    TopicSpec {
        name: "gate-selection",
        family: "gates",
        title: "Gate event selection, path filters and selectors",
        text: include_str!("topics/gate-selection.md"),
    },
    TopicSpec {
        name: "gate-confinement",
        family: "gates",
        title: "Kernel-enforced project writable roots",
        text: include_str!("topics/gate-confinement.md"),
    },
    TopicSpec {
        name: "gate-costs",
        family: "gates",
        title: "Cost diagnosis, levers and overruns",
        text: include_str!("topics/gate-costs.md"),
    },
    TopicSpec {
        name: "gate-timings",
        family: "gates",
        title: "Per-check timings and landing cost reporting",
        text: include_str!("topics/gate-timings.md"),
    },
    TopicSpec {
        name: "gate-rounds",
        family: "gates",
        title: "Gate rules and the method of a round",
        text: include_str!("topics/gate-rounds.md"),
    },
    TopicSpec {
        name: "gates-together",
        family: "gates-together",
        title: "Measured concurrent batches and host-local acceptance",
        text: include_str!("topics/gates-together.md"),
    },
    TopicSpec {
        name: "gate-raises",
        family: "gates",
        title: "Budget raises and trusted growth counting",
        text: include_str!("topics/gate-raises.md"),
    },
    TopicSpec {
        name: "base-passes",
        family: "base-passes",
        title: "Project adoption, baseline proofs and publication audits",
        text: include_str!("topics/base-passes.md"),
    },
    TopicSpec {
        name: "slots",
        family: "slots",
        title: "Leased fixed-path checkouts kept across changes",
        text: include_str!("topics/slots.md"),
    },
    TopicSpec {
        name: "progress",
        family: "progress",
        title: "Where a series of work stands, read on request",
        text: include_str!("topics/progress.md"),
    },
    TopicSpec {
        name: "progress-views",
        family: "progress",
        title: "Progress views, related series and workspace rollups",
        text: include_str!("topics/progress-views.md"),
    },
    TopicSpec {
        name: "settlement",
        family: "progress",
        title: "Intent and gaps in a named series or milestone",
        text: include_str!("topics/settlement.md"),
    },
    TopicSpec {
        name: "milestones",
        family: "milestones",
        title: "Tracks, waves, readiness and deferral above progress series",
        text: include_str!("topics/milestones.md"),
    },
    TopicSpec {
        name: "bounded-plans",
        family: "milestones",
        title: "Bounded multi-slice plans across series, milestones, briefs and proofs",
        text: include_str!("topics/bounded-plans.md"),
    },
    TopicSpec {
        name: "schemas",
        family: "schemas",
        title: "Versioned surfaces",
        text: include_str!("topics/schemas.md"),
    },
    TopicSpec {
        name: "schemas-internal",
        family: "schemas",
        title: "Internal formats and optional view/event fields",
        text: include_str!("topics/schemas-internal.md"),
    },
    TopicSpec {
        name: "boundaries",
        family: "boundaries",
        title: "Authority and effect boundaries",
        text: include_str!("topics/boundaries.md"),
    },
    TopicSpec {
        name: "guide-topics",
        family: "overview",
        title: "Built-in contracts and run-time guide topics",
        text: include_str!("topics/guide-topics.md"),
    },
    TopicSpec {
        name: "identity-options",
        family: "identity",
        title: "Global options",
        text: include_str!("topics/identity-options.md"),
    },
    TopicSpec {
        name: "journal-resolution",
        family: "journal",
        title: "Journal directory resolution and anchors",
        text: include_str!("topics/journal-resolution.md"),
    },
];

pub(super) struct Topic {
    pub(super) name: &'static str,
    pub(super) family: &'static str,
    pub(super) title: &'static str,
    pub(super) text: Cow<'static, str>,
}

pub(super) fn topics(read_only_commands: &str) -> Vec<Topic> {
    TOPICS
        .iter()
        .map(|spec| {
            let text = if spec.text.contains("{READ_ONLY_COMMANDS}") {
                Cow::Owned(
                    spec.text
                        .replace("{READ_ONLY_COMMANDS}", read_only_commands),
                )
            } else {
                Cow::Borrowed(spec.text)
            };
            Topic {
                name: spec.name,
                family: spec.family,
                title: spec.title,
                text,
            }
        })
        .collect()
}

pub(super) fn families(topics: &[Topic]) -> Vec<&'static str> {
    let mut families = Vec::new();
    for topic in topics {
        if !families.contains(&topic.family) {
            families.push(topic.family);
        }
    }
    families
}

pub(super) fn family_title(name: &str) -> &'static str {
    match name {
        "identity" => "Identity, attribution and sessions",
        "journal" => "Journal lookup, records, references and resolution",
        "change" => "Running a change, from gates to retention",
        "forge" => "Forge delivery and observations",
        "debt" => "Review authority, debt and recovery",
        "rewrites" => "History rewrites and their evidence",
        "rules" => "Claims, evidence, journal, run and round rules",
        "cost" => "Work cost measurement and accounting",
        _ => "Topics",
    }
}

fn family_text(name: &str, topics: &[Topic]) -> String {
    let mut text = format!("{}\n", family_title(name));
    for topic in topics.iter().filter(|topic| topic.family == name) {
        text.push_str(&format!("  arc guide {:<30} {}\n", topic.name, topic.title));
    }
    text
}

pub(super) fn topic_routes(topics: &[Topic]) -> Vec<(String, String)> {
    let mut routes: Vec<_> = topics
        .iter()
        .map(|topic| {
            (
                format!("arc guide {}", topic.name),
                format!("{}\n\n{}", topic.title, topic.text),
            )
        })
        .collect();
    for family in families(topics) {
        if !topics.iter().any(|topic| topic.name == family) {
            routes.push((format!("arc guide {family}"), family_text(family, topics)));
        }
    }
    routes
}
