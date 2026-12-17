//! Index the compiled guide by semantic section and topic family.

use super::{GUIDE_TOPICS, IDENTITY_OPTIONS, JOURNAL_RESOLUTION};

struct Section {
    name: &'static str,
    family: &'static str,
    title: &'static str,
    start: &'static str,
}

#[cfg(test)]
pub(super) const SECTION_COUNT: usize = SECTIONS.len();

const SECTIONS: &[Section] = &[
    Section { name: "overview", family: "overview", title: "Arc and Git ownership", start: "arc — persistent context and guarded workflow state over plain Git for agentic coding arcs." },
    Section { name: "identity-basics", family: "identity", title: "Attribution and model evidence", start: "SAY WHO YOU ARE (before the first write)" },
    Section { name: "identity-events", family: "identity", title: "Event ordering, cursors and read-only commands", start: "  Local change, repository and replica IDs are totally ordered by issuance" },
    Section { name: "identity-sessions", family: "identity", title: "Harness and session detection", start: "  Claude Code's Remote Control supplies `CLAUDE_CODE_BRIDGE_SESSION_ID` to" },
    Section { name: "workspace", family: "workspace", title: "Workspace orientation", start: "FROM A WORKSPACE ROOT (outside a project)" },
    Section { name: "orient", family: "orient", title: "Project orientation, onboarding and plans", start: "ORIENT INSIDE A PROJECT (start here, in this order)" },
    Section { name: "journal-lookup", family: "journal", title: "Artifact lookup, archival and project queues", start: "  Shelve a discussion with journal archive FILE --unresolved --note REASON." },
    Section { name: "sandbox", family: "sandbox", title: "Destructive rehearsals", start: "SANDBOX (rehearse something destructive)" },
    Section { name: "questions", family: "questions", title: "Discussions, questions and decisions", start: "SETTLE A QUESTION (before it is work)" },
    Section { name: "change-commands", family: "change", title: "Change lifecycle commands", start: "RUN A CHANGE" },
    Section { name: "change-bundles", family: "change", title: "History export, objects and custody", start: "  Change history checksums hash compact JSON with recursively sorted object" },
    Section { name: "change-gates", family: "change", title: "Gate execution and atomic review input", start: "  A gate runs where its change lives, under `arc guide gate-confinement`." },
    Section { name: "probes", family: "probes", title: "Acceptance probes and brief bases", start: "  Each acceptance probe declared on the patchset's brief blocks readiness" },
    Section { name: "change-integration", family: "change", title: "Replay, integration shapes and shipped evidence", start: "  `snapshot` and `integrate` refuse a patchset containing a commit whose raw" },
    Section { name: "change-landing", family: "change", title: "Landings and must-land-together relations", start: "  Some changes must reach their target together or not at all. `arc metadata" },
    Section { name: "cleanup", family: "cleanup", title: "Integration cleanup and retained checkouts", start: "  `integration.cleanup` governs branch and worktree cleanup after integration" },
    Section { name: "change-finalization", family: "change", title: "Retention, checkouts and release copy", start: "  Integration prints the integrated revision and closure event before" },
    Section { name: "delivery", family: "delivery", title: "Preparing delivered changes", start: "PREPARE A DELIVERED CHANGE" },
    Section { name: "replicas", family: "replicas", title: "Replica pairing, authority and publication", start: "PAIR REPLICA STORES" },
    Section { name: "journal-records", family: "journal", title: "Keeping facts during work", start: "KEEP WHAT THE WORK DISCOVERS (mid-change, before it is lost)" },
    Section { name: "journal-references", family: "journal", title: "Pinned references, living documents and published pages", start: "STANDING REFERENCES (what a project keeps coming back to)" },
    Section { name: "journal-workbenches", family: "journal", title: "Workbenches for working material", start: "WORKBENCHES (working material in the journal)" },
    Section { name: "ending", family: "ending", title: "Session endings and global memory", start: "END A SESSION (what the next one reads)" },
    Section { name: "profiles", family: "profiles", title: "Change profiles", start: "PROFILES (--profile, default local)" },
    Section { name: "forge-delivery", family: "forge", title: "Forge identity, delivery and disclosure", start: "FORGE" },
    Section { name: "forge-observations", family: "forge", title: "Observations, custody and evidence origins", start: "  forge observe CHANGE --file frontier.json [--json] admits an adapter's" },
    Section { name: "debt-review", family: "debt", title: "Review authority, independence and policy", start: "REVIEW COVERAGE AND DEBT" },
    Section { name: "debt-obligations", family: "debt", title: "Debt declarations, coverage and corroboration", start: "  A debt is declared with `arc debt <change> --reason <why>`, or at the merge" },
    Section { name: "debt-recovery", family: "debt", title: "Owed work, audits and findings after integration", start: "  Coming back to owed work:" },
    Section { name: "debt-clearance", family: "debt", title: "Dated ladder capability and clearance", start: "REVIEW CLEARANCE" },
    Section { name: "assurance", family: "assurance", title: "Review assurance and staleness", start: "REVIEW ASSURANCE" },
    Section { name: "repair", family: "repair", title: "Finding repair and bounded rounds", start: "REVIEW AND REPAIR" },
    Section { name: "contributions", family: "contributions", title: "Contribution roles and canonical Git trailers", start: "CONTRIBUTION TRAILERS" },
    Section { name: "rewrites-operations", family: "rewrites", title: "Signing, trailer edits and tags", start: "HISTORY REWRITES" },
    Section { name: "rewrites-evidence", family: "rewrites", title: "Recorded revisions and atomic rewrite maps", start: "  A commit that any recorded verdict or audit read, that a patchset recorded" },
    Section { name: "history", family: "history", title: "The history model", start: "THE HISTORY MODEL" },
    Section { name: "candidates", family: "candidates", title: "Registration, received evidence, selection and promotion", start: "CANDIDATES" },
    Section { name: "context", family: "context", title: "Reads, declarations and provenance", start: "CONTEXT" },
    Section { name: "rules-claims", family: "rules", title: "Concurrent claims, lanes and recovery", start: "RULES THAT CHANGE WHAT YOU DO" },
    Section { name: "rules-evidence", family: "rules", title: "Trees, attribution and acceptance evidence", start: "  - Gate evidence binds to a tree, not to a commit. A change sitting behind" },
    Section { name: "rules-journal", family: "rules", title: "Journal ownership, events and spool safety", start: "  - The journal lives outside the repo, so worktrees stay clean. Cross-session" },
    Section { name: "rules-runs", family: "rules", title: "Dispatches, executor bindings and native children", start: "  - `arc run dispatch` names exactly one subject: `--change <id>`, `--fork" },
    Section { name: "cost-measurement", family: "cost", title: "Selection, measurement and pricing", start: "  - `arc cost show <change|journal-file>... [--json]` reports what the executor" },
    Section { name: "cost-accounting", family: "cost", title: "Counters, coverage and accounting bases", start: "    A harness's native counters add only within that harness: a raw input sum across" },
    Section { name: "cost-spans", family: "cost", title: "Session spans, allocation and estimates", start: "    A recording beginning before its session's first dispatch has" },
    Section { name: "cost-identity", family: "cost", title: "Lineage, participants, liveness and child families", start: "    Lineage relatives are plain session ids. A non-id reference makes" },
    Section { name: "cost-selection", family: "cost", title: "Range and footprint selection", start: "  - `arc cost show` selects the union of its positional targets, change ids" },
    Section { name: "cost-retention", family: "cost", title: "Retained usage facts", start: "  - `arc cost retain <change|journal-file>` keeps, per bound or participating" },
    Section { name: "cost-commits", family: "cost", title: "Commit accounting and Git notes", start: "  - `arc cost show --commit <rev> [--json]` answers for a commit, which has" },
    Section { name: "cost-evidence", family: "cost", title: "Portable attribution evidence", start: "  - `arc cost evidence <change|journal-file>... | --all` writes the evidence" },
    Section { name: "rules-rounds", family: "rules", title: "Round endings and execution roles", start: "  - A bounded round records what it deliberately left, so the next round" },
    Section { name: "exit-codes", family: "exit-codes", title: "Exit codes and blocker precedence", start: "EXIT CODES" },
    Section { name: "files", family: "files", title: "Configuration, build storage and retention", start: "FILES" },
    Section { name: "gates", family: "gates", title: "Gate declarations and selection", start: "GATES" },
    Section { name: "gate-confinement", family: "gates", title: "Kernel-enforced project writable roots", start: "GATE CONFINEMENT" },
    Section { name: "gate-costs", family: "gates", title: "Cost diagnosis, levers and check timings", start: "GATE COSTS" },
    Section { name: "gate-rounds", family: "gates", title: "Gate rules and the method of a round", start: "GATE ROUNDS" },
    Section { name: "gates-together", family: "gates-together", title: "Measured concurrent batches and host-local acceptance", start: "GATES TOGETHER" },
    Section { name: "gate-raises", family: "gates", title: "Budget raises and trusted growth counting", start: "GATE RAISES" },
    Section { name: "base-passes", family: "base-passes", title: "Project adoption, baseline proofs and publication audits", start: "BASE PASSES" },
    Section { name: "slots", family: "slots", title: "Leased fixed-path checkouts kept across changes", start: "SLOTS" },
    Section { name: "progress", family: "progress", title: "Where a series of work stands, read on request", start: "PROGRESS" },
    Section { name: "settlement", family: "progress", title: "Intent and gaps in a named series or milestone", start: "SETTLEMENT" },
    Section { name: "milestones", family: "milestones", title: "Tracks, waves, readiness and deferral above progress series", start: "MILESTONES" },
    Section { name: "bounded-plans", family: "milestones", title: "Bounded multi-slice plans across series, milestones, briefs and proofs", start: "BOUNDED PLANS" },
    Section { name: "schemas", family: "schemas", title: "Versioned surfaces", start: "SCHEMAS" },
    Section { name: "boundaries", family: "boundaries", title: "Authority and effect boundaries", start: "WHAT ARC WILL NOT DO" },
];

pub(super) struct Topic<'a> {
    pub(super) name: &'static str,
    pub(super) family: &'static str,
    pub(super) title: &'static str,
    pub(super) text: &'a str,
}

pub(super) fn topics(text: &str) -> Vec<Topic<'_>> {
    let offsets: Vec<_> = SECTIONS
        .iter()
        .map(|section| {
            text.lines()
                .scan(0, |offset, line| {
                    let at = *offset;
                    *offset += line.len() + 1;
                    Some((at, line))
                })
                .find(|(_, line)| *line == section.start)
                .expect("compiled semantic section exists")
                .0
        })
        .collect();
    let mut topics: Vec<_> = SECTIONS
        .iter()
        .enumerate()
        .map(|(i, section)| Topic {
            name: section.name,
            family: section.family,
            title: section.title,
            text: &text[offsets[i]..*offsets.get(i + 1).unwrap_or(&text.len())],
        })
        .collect();
    topics.push(Topic {
        name: "guide-topics",
        family: "overview",
        title: "Built-in contracts and run-time guide topics",
        text: GUIDE_TOPICS,
    });
    topics.push(Topic {
        name: "identity-options",
        family: "identity",
        title: "Global options",
        text: IDENTITY_OPTIONS,
    });
    topics.push(Topic {
        name: "journal-resolution",
        family: "journal",
        title: "Journal directory resolution and anchors",
        text: JOURNAL_RESOLUTION,
    });
    topics
}

pub(super) fn families(topics: &[Topic<'_>]) -> Vec<&'static str> {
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

fn family_text(name: &str, topics: &[Topic<'_>]) -> String {
    let mut text = format!("{}\n", family_title(name));
    for topic in topics.iter().filter(|topic| topic.family == name) {
        text.push_str(&format!("  arc guide {:<30} {}\n", topic.name, topic.title));
    }
    text
}

pub(super) fn topic_routes(topics: &[Topic<'_>]) -> Vec<(String, String)> {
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
