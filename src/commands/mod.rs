use crate::bundle::{Bundle, ValidatedBundle};
mod accept;
mod accept_checkout;
mod accept_effects;
mod audit;
mod bundle_io;
mod bundle_output;
pub(crate) mod candidate;
mod chain;
mod changelog;
pub(crate) mod checkpoint;
mod claims;
mod config_cmd;
pub(crate) mod coordinate;
mod cost;
mod cost_commit;
mod cost_liveness;
mod cost_read;
mod cost_table;
pub(crate) mod debt_list;
mod diff;
pub mod disposition;
mod doctor;
mod external;
pub mod feedback;
mod findings;
mod forge_cmd;
pub(crate) mod fork;
mod gate_raise;
mod gate_reports;
mod gate_suspension;
pub use gate_raise::raise_budget;
pub use gate_suspension::{resume_budgets, suspend_budgets};
mod gatekeeping;
mod history;
mod hooks;
pub(crate) mod land;
mod lifecycle;
pub(crate) mod messaging;
pub mod milestone;
mod observe;
mod pass;
mod policy_cmd;
pub mod progress;
mod publication;
pub use publication::publication;
pub(crate) mod provisional;
pub use provisional::{check_provisional, resolve as resolve_provisional};
mod native_child;
pub(crate) mod receipt;
pub(crate) mod relations;
mod replica;
mod rescue;
pub(crate) mod review;
mod review_ladder;
mod rewrite;
pub(crate) mod roles;
pub mod run;
pub(crate) mod sandbox;
pub(crate) mod scaffold;
pub(crate) mod selection;
pub(crate) mod slots;
mod snapshot_attribution;
mod squash;
pub(crate) use scaffold::{
    available as scaffolds_available, default_for_kind as scaffold_default_for_kind,
    resolve as scaffold_resolve, BUILT_IN as SCAFFOLD_BUILT_IN,
};
mod stats;
mod timeline;
mod workspace;
mod worktree_removal;

use crate::config;
use crate::coordinate::ModelSubject;
use crate::gates;
use crate::gitio;
use crate::ids;
use crate::model::*;
use crate::render;
use crate::state::{self, ChangeState};
use crate::status::{self, StatusReport};
use crate::store::{Store, TransitionLock};
pub use accept::{accept, accept_role_refusal, AcceptArgs};
use anyhow::{bail, Context, Result};
pub use audit::{audit, declare_debt, AuditArgs, IneligibleInputs};
pub use bundle_io::{export_bundle, import_bundle};
pub use chain::chain;
pub(crate) use changelog::advisory_changelog_none;
pub use changelog::changelog;
pub(crate) use checkpoint::handoff_line as checkpoint_handoff_line;
pub use checkpoint::{list_checkpoints, record_checkpoint, show_checkpoint};
pub use claims::{claim, release_claim, stage, take};
use clap::ValueEnum;
pub use config_cmd::check_writable;
pub(crate) use cost::backend_sets as cost_backend_sets;
pub(crate) use cost::entries_held_most as cost_entries_held_most;
pub use cost::{
    export_evidence as export_cost_evidence, retain_cost, show_cost, Allocation as CostAllocation,
    CostQuery, GROUPINGS as COST_GROUPINGS,
};
pub use cost_commit::{note_cost, show_commit_cost};
pub use diff::{diff, DiffArgs};
pub use doctor::run as run_doctor;
pub use external::{record_verdict as record_external_verdict, ExternalVerdictArgs};
pub use findings::{findings, FindingsFormat};
pub use forge_cmd::{
    forge_checks, forge_declare, forge_ingest, forge_link, forge_observe, forge_observe_example,
    forge_pr_state, ForgeIngestArgs,
};
pub use gate_reports::{
    compare_gates, gate_admission, gate_admission_cancel, gate_pair, gate_paths, gate_report,
    init_budgets, measure_gates, over_budgets, PairSelection,
};
pub(crate) use gatekeeping::dependency_order;
pub use gatekeeping::{
    check_selection, close, done, hold, integrate, rebase, release_hold, snapshot_with_verify,
    verify, CloseArgs, DebtDeclaration, IntegrateArgs, RebaseOptions, VerifyArgs,
};
pub use history::{record_rewrite, resolve_rewritten, withdraw_rewrite};
pub use hooks::{
    hook_run, install as hooks_install, query_commit, status as hooks_status,
    uninstall as hooks_uninstall,
};
pub use lifecycle::{
    begin, brief, guard_decision, is_blocked, iterating, list, metadata, query, read_metadata,
    set_review_rounds, show_selection, status_cmd,
};
pub(crate) use lifecycle::{print_projected, status_output};
pub use messaging::{catchup, message, messages};
pub use observe::{events, ledger_status, watch, EventsArgs, WatchArgs, WatchQuorum};
pub use pass::{abandon_pass, complete_pass, list_passes, open_pass};
pub use policy_cmd::{path as policy_path, show as policy_show, write as policy_write};
pub use receipt::{
    ingest as ingest_receipt, template as receipt_template, ItemKind as ReceiptItemKind,
};
pub use replica::{
    confirm_return as replica_confirm_return, export as replica_export, id as replica_id,
    import as replica_import, init as replica_init, offer as replica_offer, pair as replica_pair,
    reclaim as replica_reclaim, status as replica_status,
};
pub use rescue::rescue;
pub use review::{
    comment, finding, keep, read_review, reply, resolve, review, review_start, ReviewArgs,
};
pub use review_ladder::{import as review_ladder_import, show as review_ladder_show};
pub use rewrite::{
    instructions_git, sign as rewrite_sign, trailers as rewrite_trailers, SignArgs, TrailerArgs,
};
pub use run::{
    bind_run, dispatch_run, end_run, list_runs, BindingInput, DispatchInput, EndingInput,
};
use serde::Serialize;
pub use stats::{stats, StatsSelection, StatsView};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
pub use timeline::log;
pub use workspace::{
    report_rules_help, restack, workspace, RankBasis, StorageSelection, WorkspaceScope,
    WorkspaceView,
};

/// Read-only commands that read the ledger once and render it: each shares
/// one read of every ledger file, the privilege scope, each change's state
/// and the readable states across the store handles it opens. Followers
/// manage fresh reads themselves: `watch` invalidates on notices or fallback,
/// and `events` reads afresh. Neither uses this command-wide scope.
pub(crate) const SHARED_READ_COMMANDS: &[&str] = &[
    "status",
    "show",
    "check",
    "explain",
    "list",
    "catchup",
    "stats",
    "gates",
    "gates admission",
    "gates compare",
    "workspace gates",
    "run cost show",
    "run cost evidence",
    "workspace inbox",
    "workspace inventory",
    "workspace backlog",
    "workspace report",
    "journal open",
    "progress",
    "progress list",
    "coordinate",
    "milestone",
    "workspace progress",
    "workspace milestones",
];

/// The commands that record nothing, in every form and flag. An invocation of
/// one reads the ledger through a handle that never parses the invoking
/// checkout's append policy and refuses every append, and the guide prints its
/// list from here.
pub(crate) const READ_ONLY_COMMANDS: &[&str] = &[
    "guide",
    "forge show",
    "status",
    "trailers",
    "show",
    "check",
    "explain",
    "findings",
    "log",
    "list",
    "is-blocked",
    "catchup",
    "stats",
    "gates",
    "gates admission",
    "gates compare",
    "gates measure",
    "gates paths",
    "gates over",
    "workspace gates",
    "diff",
    "chain",
    "events",
    "ledger status",
    "watch",
    "replica id",
    "replica export",
    "replica status",
    "replica bundle",
    "replica bundle export",
    "env",
    "completions",
    "mangen",
    "fork list",
    "slots status",
    "fork thread",
    "history resolve",
    "candidate show",
    "candidate list",
    "receipt template",
    "checkpoint show",
    "checkpoint list",
    "run list",
    "run cost",
    "run cost show",
    "run cost evidence",
    "policy show",
    "rounds",
    "rounds ladder",
    "rounds ladder show",
    "rounds external",
    "rounds pass",
    "rounds pass list",
    "policy path",
    "config",
    "sandbox diff",
    "doctor",
    "hooks status",
    "instructions git",
    "workspace list",
    "workspace inbox",
    "workspace inventory",
    "workspace backlog",
    "workspace report",
    "workspace reconcile",
    "workspace watch",
    "workspace pins",
    "workspace progress",
    "workspace milestones",
    "progress",
    "progress list",
    "coordinate",
    "milestone",
    "restack",
    "journal dir",
    "journal doctor",
    "journal source",
    "journal reconcile",
    "journal scaffolds",
    "journal questions",
    "journal events",
    "journal pins",
    "journal render",
    "journal open",
    "journal list",
    "journal show",
    "journal stamp",
    "journal lane list",
    "journal workbench list",
    "journal workbench show",
    "journal export",
    "replica",
    "receipt",
    "slots",
    "fork",
    "history",
    "candidate",
    "context",
    "checkpoint",
    "run",
    "policy",
    "forge",
    "sandbox",
    "ledger",
    "hooks",
    "instructions",
    "workspace",
    "journal",
];

pub struct Ctx {
    pub cwd: PathBuf,
    /// The invocation is one of `READ_ONLY_COMMANDS`.
    pub reads_only: bool,
    pub actor: String,
    /// Where `actor` came from. A fallback identity is announced the first
    /// time an event would carry it, because an operator cannot correct an
    /// append-only misattribution after the fact.
    pub actor_source: ActorSource,
    /// The checkout's Git identity when `actor` was derived from the harness
    /// session, recorded on each event as its operator.
    pub operator: Option<String>,
    /// Set once the fallback warning has been printed, so one command says it
    /// once however many events it appends.
    pub fallback_announced: std::sync::atomic::AtomicBool,
    pub harness: Option<String>,
    pub session: Option<String>,
    /// Private session link stored in events, never in Git-published text.
    pub session_link: Option<String>,
    /// Declared model slug with optional `#effort`. An absent declaration
    /// leaves the invocation to resolve its model from the acting session store.
    pub model: Option<String>,
    pub model_source: Option<ModelSource>,
    /// Detection can supply the recorder's store answer before the represented
    /// subject is resolved. Only the recorder's session verdict travels with it.
    pub invoker_attribution: std::sync::Arc<std::sync::OnceLock<ModelAttribution>>,
    /// Subagent lineage diagnostic from the invoker's session store when parent
    /// model attribution was withheld, announced once on stderr by a write.
    pub subagent_diagnostic: std::sync::Arc<std::sync::OnceLock<Option<String>>>,
    /// Set once the withheld-model subagent warning has been printed on stderr.
    pub subagent_warning_announced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Attribution shared by every event and checkout view of this invocation.
    pub model_attribution: std::sync::Arc<std::sync::OnceLock<ModelAttribution>>,
    /// Set once a write-time model-unavailability explanation has been printed
    /// to stderr, so one invocation explains a failed lookup once however many
    /// events it appends.
    pub model_unavailable_announced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Subject a lead runs delegated ceremony for (`--on-behalf-of`). The
    /// effective author of any event is `on_behalf_of.unwrap_or(actor)`.
    pub on_behalf_of: Option<String>,
    /// True when this context targets a registered partner repository rather
    /// than the invoking checkout, so `store()` ignores any single-repo
    /// `ARC_DATA_DIR` override.
    pub for_partner_repo: bool,
    /// Verified mutual cross-repository `(partner_repository_id, partner_change_id)`
    /// partners being landed together in the current coordinated multi-repo
    /// `arc land`, ignored only for that landing.
    pub ignored_cross_repo_lands_with: BTreeSet<(String, String)>,
}

const POLL_MIN: Duration = Duration::from_millis(100);
const POLL_MAX: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum WatchUntil {
    Snapshot,
    Stalled,
    Reviewed,
    Approved,
    GatesGreen,
    Ready,
    Blocked,
    BriefRecorded,
    Integrated,
    Closed,
    ItemReady,
    WaveDone,
}

impl WatchUntil {
    fn label(self) -> &'static str {
        match self {
            WatchUntil::Snapshot => "snapshot",
            WatchUntil::Stalled => "stalled",
            WatchUntil::Reviewed => "reviewed",
            WatchUntil::Approved => "approved",
            WatchUntil::GatesGreen => "gates-green",
            WatchUntil::Ready => "ready",
            WatchUntil::Blocked => "blocked",
            WatchUntil::BriefRecorded => "brief-recorded",
            WatchUntil::Integrated => "integrated",
            WatchUntil::Closed => "closed",
            WatchUntil::ItemReady => "item-ready",
            WatchUntil::WaveDone => "wave-done",
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum StageArg {
    Started,
    SpecRead,
    Implementing,
    Verifying,
    BlockedOn,
}

impl From<StageArg> for ClaimStage {
    fn from(stage: StageArg) -> Self {
        match stage {
            StageArg::Started => ClaimStage::Started,
            StageArg::SpecRead => ClaimStage::SpecRead,
            StageArg::Implementing => ClaimStage::Implementing,
            StageArg::Verifying => ClaimStage::Verifying,
            StageArg::BlockedOn => ClaimStage::BlockedOn,
        }
    }
}

fn locked_state(store: &Store, reference: &str) -> Result<(String, TransitionLock, ChangeState)> {
    let change_id = store.resolve_change(reference)?;
    let transition = store.lock_transition(&change_id)?;
    let state = store.state(&change_id)?;
    Ok((change_id, transition, state))
}

/// A pause the test suite injects into a command, so an act that lands
/// mid-command is exercised on purpose. `var` names an environment variable
/// holding a file path; the command waits for that file to exist. Unset,
/// which is every run that is not a test, this does nothing.
fn pause_until_released(var: &str) -> Result<()> {
    let Some(release) = std::env::var_os(var) else {
        return Ok(());
    };
    let release = Path::new(&release);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !release.exists() {
        if Instant::now() >= deadline {
            bail!("{var}: {} never appeared", release.display());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn ensure_append_allowed(state: &ChangeState, payload: &Payload) -> Result<()> {
    let permission = append_permission(payload);
    let Some(closure) = &state.closure else {
        return match permission {
            AppendPermission::OpenOnly
            | AppendPermission::AnyPhaseFact
            | AppendPermission::OpenOrIntegratedFact => Ok(()),
            AppendPermission::IntegratedOnlyFact => {
                bail!("event may be recorded only after integration")
            }
            AppendPermission::LifecycleOwned | AppendPermission::OpaqueImported => {
                bail!("event lifecycle is owned internally")
            }
        };
    };

    let outcome = match closure.outcome {
        Closure::Integrated => "integrated",
        Closure::Abandoned => "abandoned",
        Closure::Superseded => "superseded",
    };
    match permission {
        AppendPermission::AnyPhaseFact => Ok(()),
        AppendPermission::OpenOrIntegratedFact if closure.outcome == Closure::Integrated => Ok(()),
        AppendPermission::IntegratedOnlyFact if closure.outcome == Closure::Integrated => Ok(()),
        AppendPermission::OpenOnly => {
            bail!(
                "change {} is {outcome}; event is open-only",
                state.change_id
            )
        }
        AppendPermission::OpenOrIntegratedFact => {
            let (subject, verb) = if matches!(payload, Payload::ChangelogRecorded { .. }) {
                ("changelog entries", "require")
            } else {
                ("event", "requires")
            };
            bail!(
                "change {} is {outcome}; {subject} {verb} an open or integrated change",
                state.change_id
            )
        }
        AppendPermission::IntegratedOnlyFact => bail!(
            "change {} is {outcome}; event requires an integrated change",
            state.change_id
        ),
        AppendPermission::LifecycleOwned | AppendPermission::OpaqueImported => {
            bail!("event lifecycle is owned internally")
        }
    }
}

pub(crate) use crate::model::ReaderModel;

impl Ctx {
    /// The ledger handle every path of this invocation reads and appends
    /// through. A read-only command's handle never parses the invoking
    /// checkout's append policy and refuses every append.
    pub(crate) fn store(&self) -> Result<Store> {
        if self.for_partner_repo {
            Store::discover_for_partner(&self.cwd, self.reads_only)
        } else if self.reads_only {
            Store::discover_for_reading(&self.cwd)
        } else {
            Store::discover(&self.cwd)
        }
    }

    pub(crate) fn resolve_model(&self) -> ModelAttribution {
        let invoker = self.invoker_attribution.get_or_init(|| {
            let (attribution, diagnostic) = crate::context::resolve_model_with_subagent_diagnostic(
                self.model.as_deref(),
                self.model_source,
                self.harness.as_deref(),
                self.session.as_deref(),
            );
            let _ = self.subagent_diagnostic.set(diagnostic);
            attribution
        });
        let Some(subject) = self.on_behalf_of.as_deref().and_then(ModelSubject::parse) else {
            if !self.reads_only && self.model.is_none() {
                if let Some(diagnostic) = self.subagent_diagnostic.get().and_then(Option::as_deref)
                {
                    self.announce_subagent_diagnostic(diagnostic);
                }
            }
            return invoker.clone();
        };
        self.model_attribution
            .get_or_init(|| {
                // Only --model can override a subject declaration. ARC_MODEL
                // and observations of the recorder belong to the recorder.
                let declared = if self.model_source == Some(ModelSource::Flag) {
                    self.model.as_deref()
                } else {
                    subject.model
                };
                let (attribution, diagnostic) =
                    crate::context::resolve_model_with_subagent_diagnostic(
                        declared,
                        declared.map(|_| ModelSource::Flag),
                        Some(subject.harness),
                        subject.session,
                    );
                if !self.reads_only && declared.is_none() {
                    if let Some(diagnostic) = diagnostic.as_deref() {
                        self.announce_subagent_diagnostic(diagnostic);
                    }
                }
                ModelAttribution {
                    session_verdict: invoker.session_verdict.clone(),
                    ..attribution
                }
            })
            .clone()
    }

    fn announce_subagent_diagnostic(&self, diagnostic: &str) {
        if !self
            .subagent_warning_announced
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            eprintln!("warning: model attribution withheld: {diagnostic}");
        }
    }

    /// Refuse an identity no write may record: a placeholder harness,
    /// session, actor or on-behalf-of subject, an actor of the
    /// `harness:model` form carrying a placeholder, a declared model that
    /// is a placeholder or a session id, or no actor at all. A value nobody
    /// established is omitted, never declared, and an undeclared model is the
    /// one arc observes; an event records an actor, so a write nobody can
    /// attribute refuses. Every command outside `READ_ONLY_COMMANDS` asks this
    /// before it acts, `--dry-run` included, except the Git hook entry point,
    /// which records no identity; a read is never refused.
    pub(crate) fn ensure_fresh_identity(&self) -> Result<()> {
        use crate::coordinate::{actor_defect, is_placeholder, model_defect};
        if let Some(subject) = self.on_behalf_of.as_deref().and_then(ModelSubject::parse) {
            if let Some(model) = subject.model {
                // A subject that names no session is judged against the
                // caller's, whose id may stand where the model belongs. One
                // that names its own is not: a caller's session may be
                // called what the subject's model is.
                let session = subject.session.or(self.session.as_deref());
                if let Some(defect) = model_defect(model, session) {
                    bail!(
                        "--on-behalf-of/ARC_ON_BEHALF_OF declares model {model:?}: {}",
                        defect.reason()
                    );
                }
            }
        }
        if let Some(model) = self.model.as_deref() {
            if let Some(defect) = model_defect(model, self.session.as_deref()) {
                let remedy = match self.model_source {
                    Some(ModelSource::Flag) => "drop --model",
                    _ => "unset ARC_MODEL",
                };
                bail!(
                    "declared model {model:?}: {}; {remedy}, and arc records the observed model",
                    defect.reason()
                );
            }
        }
        for (name, value) in [
            ("--harness/ARC_HARNESS", &self.harness),
            ("--session/ARC_SESSION", &self.session),
        ] {
            if let Some(value) = value.as_deref().filter(|value| is_placeholder(value)) {
                bail!(
                    "{name} {value:?}: a placeholder is not an identity; unset it, and omit a \
                     value nobody established (`eval \"$(arc env)\"` exports what it detects)"
                );
            }
        }
        if self.actor_source == ActorSource::Absent {
            bail!(
                "no actor is established: pass --actor or set ARC_ACTOR (git config user.name \
                 is unset and no harness session names one)"
            );
        }
        let actor = match self.actor_source {
            ActorSource::Flag => Some(("--actor", &self.actor)),
            ActorSource::Env => Some(("ARC_ACTOR", &self.actor)),
            ActorSource::GitFallback | ActorSource::Derived | ActorSource::Absent => None,
        };
        let subject = self
            .on_behalf_of
            .as_ref()
            .map(|subject| ("--on-behalf-of/ARC_ON_BEHALF_OF", subject));
        for (name, value) in actor.into_iter().chain(subject) {
            if let Some(defect) = actor_defect(value) {
                bail!(
                    "{name} {value:?}: {}; declare the actor who is acting, or leave it \
                     undeclared",
                    defect.reason()
                );
            }
        }
        Ok(())
    }

    /// The same invocation representing `subject` with a fresh model-lookup
    /// slot so a session-form subject resolves its own session store.
    pub(crate) fn with_on_behalf_of(&self, subject: String) -> Ctx {
        Ctx {
            cwd: self.cwd.clone(),
            reads_only: self.reads_only,
            actor: self.actor.clone(),
            actor_source: self.actor_source,
            operator: self.operator.clone(),
            fallback_announced: std::sync::atomic::AtomicBool::new(
                self.fallback_announced
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
            harness: self.harness.clone(),
            session: self.session.clone(),
            session_link: self.session_link.clone(),
            model: self.model.clone(),
            model_source: self.model_source,
            invoker_attribution: self.invoker_attribution.clone(),
            subagent_diagnostic: self.subagent_diagnostic.clone(),
            subagent_warning_announced: self.subagent_warning_announced.clone(),
            model_attribution: Default::default(),
            model_unavailable_announced: Default::default(),
            on_behalf_of: Some(subject),
            for_partner_repo: self.for_partner_repo,
            ignored_cross_repo_lands_with: self.ignored_cross_repo_lands_with.clone(),
        }
    }

    /// The same invocation pointed at another checkout.
    ///
    /// Identity travels with the command, not with the directory, so a run
    /// that has to happen in a different tree — a batch working from the
    /// primary worktree, a gate run belonging to the change's own — records
    /// the same actor, harness, session, and subject it would have recorded
    /// where it was typed.
    pub(crate) fn with_cwd(&self, cwd: PathBuf) -> Ctx {
        Ctx {
            cwd,
            reads_only: self.reads_only,
            actor: self.actor.clone(),
            actor_source: self.actor_source,
            operator: self.operator.clone(),
            fallback_announced: std::sync::atomic::AtomicBool::new(
                self.fallback_announced
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
            harness: self.harness.clone(),
            session: self.session.clone(),
            session_link: self.session_link.clone(),
            model: self.model.clone(),
            model_source: self.model_source,
            invoker_attribution: self.invoker_attribution.clone(),
            subagent_diagnostic: self.subagent_diagnostic.clone(),
            subagent_warning_announced: self.subagent_warning_announced.clone(),
            model_attribution: self.model_attribution.clone(),
            model_unavailable_announced: self.model_unavailable_announced.clone(),
            on_behalf_of: self.on_behalf_of.clone(),
            for_partner_repo: self.for_partner_repo,
            ignored_cross_repo_lands_with: self.ignored_cross_repo_lands_with.clone(),
        }
    }

    pub(crate) fn with_partner_cwd(&self, cwd: PathBuf, partner: bool) -> Ctx {
        let mut next = self.with_cwd(cwd);
        next.for_partner_repo = partner;
        next
    }

    pub(crate) fn with_ignored_cross_repo_lands_with(
        &self,
        ignored: BTreeSet<(String, String)>,
    ) -> Ctx {
        let mut next = self.with_cwd(self.cwd.clone());
        next.ignored_cross_repo_lands_with = ignored;
        next
    }

    /// The sandbox prefix that puts `path` out of this invocation's reach, or
    /// `None` when arc may run a command there and write beneath it.
    ///
    /// Every lookup that follows a path out of a record asks here, so one rule
    /// answers for all of them: gates, replays, spool promotion, and worktree
    /// cleanup either agree about what is in reach or the boundary has a hole.
    pub(crate) fn excluded_by_sandbox(&self, path: &Path) -> Result<Option<PathBuf>> {
        config::excluded_by_sandbox(&self.repository(), path)
    }

    /// Whether arc may run a command in `path` and write beneath it.
    pub(crate) fn admits_path(&self, path: &Path) -> bool {
        config::admits_path(&self.repository(), path)
    }

    /// The repository this invocation was pointed at, which a sandbox admits
    /// alongside its prefix: arc reads and writes the ledger of the repository
    /// it is run in wherever that repository sits. An invocation outside a
    /// repository has only the directory it was typed in.
    fn repository(&self) -> PathBuf {
        gitio::primary_worktree(&self.cwd).unwrap_or_else(|_| self.cwd.clone())
    }

    pub(crate) fn event(
        &self,
        store: &Store,
        change_id: &str,
        payload: Payload,
    ) -> Result<crate::store::LocalEvent> {
        self.event_at(store, change_id, chrono::Utc::now(), payload)
    }

    /// Refuse now, if this repository requires a declared actor and nobody
    /// declared one.
    ///
    /// The append itself is guarded, but `begin`, `verify`, and `land` do
    /// irreversible work before they record anything — a branch, an arbitrary
    /// command, a merge — and any of those landing while the ledger refuses
    /// the event is a worse outcome than either answer on its own. The answer
    /// comes from the store the command is about to write to, so one
    /// invocation is judged by one reading of the policy.
    pub(crate) fn ensure_declared_actor(&self, store: &Store) -> Result<()> {
        store.refuse_read_only()?;
        if self.actor_source.declared() || self.on_behalf_of.is_some() {
            return Ok(());
        }
        if !store.require_declared_actor {
            return Ok(());
        }
        self.undeclared_actor_refusal(&store.require_declared_actor_sources)
    }

    /// Refuse now, if the change's target requires a declared actor and nobody
    /// declared one. The store answers for the checkout the command was typed
    /// in, which a change can edit; the target's policy is the one integration
    /// answers to.
    pub(crate) fn ensure_target_declares_actor(&self, state: &ChangeState) -> Result<()> {
        if self.actor_source.declared() || self.on_behalf_of.is_some() {
            return Ok(());
        }
        let declarations = crate::declarations::for_change(&self.cwd, state)?;
        // An unreadable target is refused by readiness, with the blocker that
        // names it, rather than here as an unexplained error.
        if declarations.target_unreadable {
            return Ok(());
        }
        let policy = declarations.policy;
        if !policy.policy.require_declared_actor {
            return Ok(());
        }
        self.undeclared_actor_refusal(
            &policy
                .sources
                .sources_for("policy.require_declared_actor=true"),
        )
    }

    fn undeclared_actor_refusal(&self, sources: &[String]) -> Result<()> {
        let source = if sources.is_empty() {
            "source unavailable".to_string()
        } else {
            sources.join(", ")
        };
        bail!(
            "policy requires a declared actor (declared by {source}): {:?} came from {}, which nobody claimed. Pass --actor or set ARC_ACTOR.",
            self.actor,
            self.actor_source.assumed_from().unwrap_or_default()
        )
    }

    /// Say what identity is about to be recorded when nobody declared one.
    /// A derived harness session corroborated by its session store is already
    /// established by the recording, so only uncorroborated or Git-fallback
    /// identities emit the warning. The value is permanent once appended, so
    /// the moment to notice is now.
    fn announce_assumed_identity(&self, session_verdict: Option<&SessionVerdict>) {
        if self.actor_source.declared()
            || self.on_behalf_of.is_some()
            || (self.actor_source == ActorSource::Derived
                && matches!(session_verdict, Some(SessionVerdict::Corroborated)))
            || self
                .fallback_announced
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        eprintln!(
            "warning: recording actor {:?} from {}; nobody declared one. \
             Pass --actor or set ARC_ACTOR.",
            self.actor,
            self.actor_source.assumed_from().unwrap_or_default()
        );
    }

    /// Explain once on stderr when a write's model lookup could not identify a
    /// model, keeping stdout (including JSON output) clean.
    pub(crate) fn announce_model_unavailable(&self, attribution: &ModelAttribution) {
        let Some(unavailable) = attribution.provenance.model_unavailable.as_ref() else {
            return;
        };
        if !unavailable.should_warn_stderr()
            || self
                .model_unavailable_announced
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        eprintln!(
            "warning: {}",
            crate::render::one_line(&unavailable.stderr_line(self.on_behalf_of.as_deref()))
        );
    }

    /// Name the identity a verdict is recorded under when that identity also
    /// wrote the work, or when arc assumed it rather than anyone declaring it.
    ///
    /// A repository that permits self-approval still gets an honest record.
    /// The verdict stands — it is a fact about what somebody concluded — and
    /// the line says which fact keeps it from being an independent one, so an
    /// approval attributed to the author is visible at the moment it is
    /// written rather than only to whoever later reads the ledger. Reports
    /// whether it said anything, so a caller can skip a weaker line it made
    /// redundant.
    pub(crate) fn warn_verdict_not_independent(
        &self,
        patchset: &crate::state::Patchset,
        verdict: Verdict,
    ) -> bool {
        if verdict != Verdict::Approved {
            return false;
        }
        let author = self.on_behalf_of.as_deref().unwrap_or(&self.actor);
        let assumed = self
            .on_behalf_of
            .is_none()
            .then(|| self.actor_source.assumed_from())
            .flatten();
        let matched = patchset.contributor_match(author).is_some();
        if !matched && assumed.is_none() {
            return false;
        }
        let mut line = format!("warning: recorded as {author:?}");
        if matched {
            let role = if patchset.contributors.is_empty() {
                "the author of"
            } else {
                "a contributor to"
            };
            line.push_str(&format!(", who is {role} {}", patchset.id));
        }
        if let Some(source) = assumed {
            line.push_str(&format!(" (identity assumed from {source})"));
        }
        line.push_str(
            "; this verdict shows that a review happened, not that it was independent of \
             whoever wrote the work, so it cannot discharge an independent-review debt.",
        );
        eprintln!("{line}");
        true
    }

    /// The models a reader's independence is judged under: the one its read
    /// records, and the one its session store observed where that
    /// contradicts the declaration. Models are compared without effort, so
    /// an observation naming the declared model at another effort adds none.
    pub(crate) fn reader_models(&self) -> Vec<ReaderModel> {
        let attribution = self.resolve_model();
        ReaderModel::judged(
            attribution.model.as_deref(),
            attribution
                .provenance
                .model_disagreement
                .as_ref()
                .map(|disagreement| disagreement.observed.as_str()),
        )
    }

    /// Elect from committed destination policy and the operator layer. New
    /// reads of integrated work use the destination's current dated list.
    pub(crate) fn tiebreak_reviewer(
        &self,
        state: &ChangeState,
        subject: &crate::state::Patchset,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<crate::policy::TiebreakReviewer>> {
        let integrated = state.is_closed();
        let target = if integrated {
            crate::declarations::accepted_target(state)
        } else {
            &state.target_branch
        };
        let policy =
            crate::policy::load_at(&self.cwd, &crate::gitio::branch_head(&self.cwd, target)?)?;
        let attribution = self.resolve_model();
        Ok(crate::review_independence::tiebreak(
            state,
            subject,
            state
                .debt
                .as_ref()
                .and_then(|debt| debt.production.as_ref()),
            &crate::review_independence::Reader {
                actor: self.on_behalf_of.as_deref().unwrap_or(&self.actor),
                target: Some(target),
                assumed: self.on_behalf_of.is_none() && self.actor_source.assumed_from().is_some(),
                session: self.session.as_deref(),
                model: attribution.model.as_deref(),
                observed: attribution
                    .provenance
                    .model_disagreement
                    .as_ref()
                    .map(|value| value.observed.as_str()),
                at,
                after_integration: integrated,
            },
            &policy.policy.tiebreak_reviewers,
        )
        .cloned())
    }

    /// Say so when a verdict is recorded under, or its reader's session store
    /// observed, a model the ledger credits to an implementer of the range it
    /// judges, at any effort, unless a tie-break election applies. Reports
    /// whether it said anything.
    pub(crate) fn warn_model_not_independent(
        &self,
        implementers: &[String],
        verdict: Verdict,
        tiebreak: bool,
    ) -> bool {
        if verdict != Verdict::Approved || tiebreak {
            return false;
        }
        let mut said = false;
        for reader in self.reader_models() {
            let Some(value) = crate::trailers::naming_model(implementers, &reader.model) else {
                continue;
            };
            let named = match &reader.declared {
                None => format!("recorded under model {:?}, which", reader.model),
                Some(_) => format!("{} is a model", reader.described()),
            };
            eprintln!(
                "warning: {named} the ledger records for an implementer of the audited range \
                 ({value}); this verdict shows that a review happened, not that it was \
                 independent of whoever wrote the work."
            );
            said = true;
        }
        said
    }

    /// Build a local fact; publication assigns its identity and invocation
    /// under the ledger lock.
    pub(crate) fn event_at(
        &self,
        store: &Store,
        change_id: &str,
        created_at: chrono::DateTime<chrono::Utc>,
        payload: Payload,
    ) -> Result<crate::store::LocalEvent> {
        if crate::gate_budget::payload_uses_budget_mode(&payload) {
            store.adopt_budget_modes()?;
        }
        if crate::gate_budget::budgeted_payload(&payload) {
            store.adopt_budgets()?;
        }
        let mut attribution = self.resolve_model();
        self.announce_assumed_identity(attribution.session_verdict.as_ref());
        self.announce_model_unavailable(&attribution);
        if self
            .on_behalf_of
            .as_deref()
            .and_then(ModelSubject::parse)
            .is_some_and(|subject| subject.session.is_none())
        {
            // A flag declares the worker's model. Only the recorder's own
            // store can establish a recorder model beside that flag.
            if let Some(recorder) = self.invoker_attribution.get() {
                attribution.provenance.recorder_model =
                    if self.model_source == Some(ModelSource::Flag) {
                        recorder
                            .provenance
                            .model_observation
                            .as_ref()
                            .map(|obs| obs.observed.clone())
                    } else {
                        recorder.model.clone()
                    };
            }
        }
        // The store's verdict on the session this event names, whether
        // detection supplied it or the caller declared it.
        let session_resolution = attribution
            .session_verdict
            .as_ref()
            .map(SessionVerdict::resolution);
        let session_resolution_reason = attribution
            .session_verdict
            .as_ref()
            .and_then(SessionVerdict::reason)
            .map(str::to_string);
        Ok(crate::store::LocalEvent::draft(Event {
            schema_version: SCHEMA_VERSION,
            event_id: String::new(),
            repository_id: store.repository_id.clone(),
            change_id: change_id.to_string(),
            actor: self.actor.clone(),
            actor_source: Some(self.actor_source),
            operator: self.operator.clone(),
            on_behalf_of: self.on_behalf_of.clone(),
            model: attribution.model,
            model_provenance: attribution.provenance,
            harness: self.harness.clone(),
            session: self.session.clone(),
            session_link: self.session_link.clone(),
            session_resolution,
            session_resolution_reason,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            created_at,
            payload,
        }))
    }

    pub(crate) fn load_state(
        &self,
        store: &Store,
        reference: &str,
    ) -> Result<(String, ChangeState)> {
        let change_id = store.resolve_change(reference)?;
        let state = store.state(&change_id)?;
        Ok((change_id, state))
    }

    pub(crate) fn load_all_states(&self, store: &Store) -> Result<BTreeMap<String, ChangeState>> {
        let mut states = BTreeMap::new();
        let read = store.read()?;
        read.rewrites()?;
        for change_id in read.change_ids()? {
            let events = read.events(&change_id)?;
            let mut state = read.project(&events)?;
            crate::replica::localize_change(&store.repository_id, &events, &mut state);
            states.insert(change_id, state);
        }
        Ok(states)
    }

    /// The declarations this change is judged by, wherever this command runs.
    ///
    /// Refuses when the target branch cannot be resolved: nothing then says
    /// what the change owes, and a run or a merge must not proceed on a guess.
    pub(crate) fn declarations(
        &self,
        state: &ChangeState,
    ) -> Result<crate::declarations::Declarations> {
        let declarations = crate::declarations::for_change(&self.cwd, state)?;
        if declarations.target_unreadable {
            bail!(
                "target branch {:?} of {} cannot be resolved, so the gate and policy \
                 declarations the change is judged by could not be read",
                state.target_branch,
                state.change_id
            );
        }
        Ok(declarations)
    }

    pub(crate) fn report(&self, store: &Store, state: &ChangeState) -> Result<StatusReport> {
        self.report_with_states(state, &*store.readable_states_shared()?)
    }

    pub(crate) fn report_for_integration(
        &self,
        store: &Store,
        state: &ChangeState,
        target: &str,
        shape: crate::integration::Shape,
    ) -> Result<StatusReport> {
        self.report_for_landing_member(store, state, target, shape, &[])
    }

    pub(crate) fn report_for_landing_member(
        &self,
        store: &Store,
        state: &ChangeState,
        target: &str,
        shape: crate::integration::Shape,
        landing_earlier_heads: &[String],
    ) -> Result<StatusReport> {
        gitio::forget_mutable_answers();
        let mut selected = state.clone();
        selected.target_branch = target.to_string();
        let declarations = crate::declarations::for_change(&self.cwd, &selected)?;
        self.integration_report_with_declarations_and_landing_heads(
            store,
            &selected,
            shape,
            declarations,
            None,
            landing_earlier_heads,
        )
    }

    /// The report an integration decides on. A declared environment probe
    /// that no clean checkout of the evaluated content can run is run in a
    /// checkout made for it, removed before this returns.
    pub(crate) fn report_evaluating_integration(
        &self,
        store: &Store,
        state: &ChangeState,
        target: &str,
        shape: crate::integration::Shape,
    ) -> Result<StatusReport> {
        gitio::forget_mutable_answers();
        let mut selected = state.clone();
        selected.target_branch = target.to_string();
        let declarations = crate::declarations::for_change(&self.cwd, &selected)?;
        let slug = selected.slug.clone();
        let confinement = declarations.gates.confine.clone();
        let create = |tree: &str| -> Result<Box<dyn status::EvaluationCheckout>> {
            let _confinement = crate::confinement::Scope::new(&confinement);
            let commit =
                gitio::commit_tree_with_parents(&self.cwd, tree, &[], "arc probe checkout")?;
            let path = lifecycle::worktree_path_for(&self.cwd, &format!("{slug}-probe"))?;
            Ok(Box::new(gatekeeping::ScratchWorktree::create_for_probe(
                &self.cwd, path, &commit,
            )?))
        };
        self.integration_report_with_declarations(
            store,
            &selected,
            shape,
            declarations,
            Some(&create),
        )
    }

    /// Queue authorization uses destination declarations at the projected revision.
    /// An unresolved destination retains review facts without policy constraints.
    pub(crate) fn report_for_queue(
        &self,
        store: &Store,
        state: &ChangeState,
        target_revision: Option<&str>,
    ) -> Result<StatusReport> {
        let declarations = match target_revision {
            Some(revision) => crate::declarations::for_change_at(&self.cwd, state, Some(revision))?,
            None => crate::declarations::Declarations {
                gates: crate::gates::GatesFile::default(),
                policy: crate::policy::PolicyFile::default(),
                notes: Vec::new(),
                target_unreadable: false,
                review_context: None,
            },
        };
        self.integration_report_with_declarations(
            store,
            state,
            crate::integration::Shape::NoFf,
            declarations,
            None,
        )
    }

    fn integration_report_with_declarations(
        &self,
        store: &Store,
        state: &ChangeState,
        shape: crate::integration::Shape,
        declarations: crate::declarations::Declarations,
        evaluate: Option<status::CreateEvaluationCheckout<'_>>,
    ) -> Result<StatusReport> {
        self.integration_report_with_declarations_and_landing_heads(
            store,
            state,
            shape,
            declarations,
            evaluate,
            &[],
        )
    }

    fn integration_report_with_declarations_and_landing_heads(
        &self,
        store: &Store,
        state: &ChangeState,
        shape: crate::integration::Shape,
        declarations: crate::declarations::Declarations,
        evaluate: Option<status::CreateEvaluationCheckout<'_>>,
        landing_earlier_heads: &[String],
    ) -> Result<StatusReport> {
        let mut selected = state.clone();
        selected.set_review_context(declarations.review_context.clone());
        let state = &selected;
        let states = store.readable_states_shared()?;
        let open_prereq_heads = status::open_prerequisite_heads(&self.cwd, state, &states);
        let mut report = status::build_at_with_shape_and_floor(
            state,
            &self.cwd,
            &declarations.gates,
            &declarations.policy,
            declarations.target_unreadable,
            dependency_status(state, &states),
            changes_blocked_by(&state.change_id, &states),
            chrono::Utc::now(),
            fork::fork_slug_for_report(&self.cwd, &state.branch)?,
            shape,
            evaluate,
            status::DangerFloor {
                open_prerequisite_heads: &open_prereq_heads,
                landing_earlier_heads,
            },
        )?;
        report.require_provisional_replay(crate::provisional::obsolete_ancestry(
            &self.cwd, state, &states,
        )?);
        report.require_lands_with(land::lands_with_report_ignoring(
            state,
            &states,
            &self.ignored_cross_repo_lands_with,
        ));
        report.require_replay_snapshot(crate::provisional::needs_replay_snapshot(
            &self.cwd, store, state,
        )?);
        provisional::attach_pending_transition(&mut report, &self.cwd, store, &state.change_id)?;
        report.declaration_notes = declarations.notes;
        report.select_mode(
            crate::integration::Mode::Authoritative,
            crate::replica::integration_refusal(store)?,
        );
        Ok(report)
    }

    pub(crate) fn report_with_states(
        &self,
        state: &ChangeState,
        states: &BTreeMap<String, ChangeState>,
    ) -> Result<StatusReport> {
        self.report_with_states_mode(state, states, false)
    }

    /// Build one open change's status report inside a multi-change listing
    /// (`catchup`, `inbox`, `workspace`), reading recorded patchset footprints
    /// only so listing never spawns per-change Git diff fallbacks.
    pub(crate) fn report_with_states_for_listing(
        &self,
        state: &ChangeState,
        states: &BTreeMap<String, ChangeState>,
    ) -> Result<StatusReport> {
        self.report_with_states_mode(state, states, true)
    }

    fn report_with_states_mode(
        &self,
        state: &ChangeState,
        states: &BTreeMap<String, ChangeState>,
        listing: bool,
    ) -> Result<StatusReport> {
        let declarations = crate::declarations::for_change(&self.cwd, state)?;
        let dep_status = dependency_status(state, states);
        let blocks = changes_blocked_by(&state.change_id, states);
        let fork = fork::fork_slug_for_report(&self.cwd, &state.branch)?;
        let open_prereq_heads = status::open_prerequisite_heads(&self.cwd, state, states);
        let floor = status::DangerFloor {
            open_prerequisite_heads: &open_prereq_heads,
            landing_earlier_heads: &[],
        };
        let mut report = if listing {
            status::build_for_listing_with_floor(
                state,
                &self.cwd,
                &declarations,
                dep_status,
                blocks,
                fork,
                floor,
            )?
        } else {
            status::build_with_floor(
                state,
                &self.cwd,
                &declarations,
                dep_status,
                blocks,
                fork,
                floor,
            )?
        };
        report.require_provisional_replay(crate::provisional::obsolete_ancestry(
            &self.cwd, state, states,
        )?);
        report.require_lands_with(land::lands_with_report_ignoring(
            state,
            states,
            &self.ignored_cross_repo_lands_with,
        ));
        report.require_replay_snapshot(crate::provisional::needs_replay_snapshot(
            &self.cwd,
            &self.store()?,
            state,
        )?);
        report.select_mode(
            crate::integration::Mode::Authoritative,
            crate::replica::integration_refusal(&self.store()?)?,
        );
        provisional::attach_pending_transition(
            &mut report,
            &self.cwd,
            &self.store()?,
            &state.change_id,
        )?;
        if crate::forge_round_trip::applies(state) {
            report.forge_view = Some(crate::forge_view::build(
                &self.store()?, &self.cwd, state, &Default::default(),
            ).unwrap_or_else(|error| serde_json::json!({"schema":"arc-forge-view/1","availability":"unavailable","diagnostic":error.to_string()})));
        }
        Ok(report)
    }

    /// Build a report for a state replayed to a past event: the latest
    /// patchset's head stands in for the live branch head, or the head the
    /// closure recorded once the replayed state is closed, so approval
    /// validity reflects what the actor saw at that point rather than the
    /// current worktree. Cross-change dependency state is still evaluated
    /// against the present ledger.
    pub(crate) fn report_as_of(
        &self,
        store: &Store,
        state: &ChangeState,
        at: Option<&str>,
    ) -> Result<StatusReport> {
        let toplevel = gitio::toplevel(&self.cwd)?;
        let declarations = crate::declarations::for_change(&self.cwd, state)?;
        let states = store.readable_states_shared()?;
        let mut report = status::build_as_of(
            state,
            &declarations.gates,
            &declarations.policy,
            declarations.target_unreadable,
            dependency_status(state, &states),
            changes_blocked_by(&state.change_id, &states),
            chrono::Utc::now(),
            Some(toplevel.as_path()),
            fork::fork_slug_for_report(&self.cwd, &state.branch)?,
        )?;
        report.require_provisional_replay(crate::provisional::obsolete_ancestry(
            &self.cwd, state, &states,
        )?);
        report.require_lands_with(land::lands_with_report_ignoring(
            state,
            &states,
            &self.ignored_cross_repo_lands_with,
        ));
        report.require_replay_snapshot(crate::provisional::needs_replay_snapshot(
            &self.cwd, store, state,
        )?);
        report.declaration_notes = declarations.notes;
        report.select_mode(
            crate::integration::Mode::Authoritative,
            crate::replica::integration_refusal(store)?,
        );
        provisional::attach_pending_transition(&mut report, &self.cwd, store, &state.change_id)?;
        if crate::forge_round_trip::applies(state) {
            report.forge_view = Some(crate::forge_view::build(
                store,
                &self.cwd,
                state,
                &crate::forge_view::Options {
                    change_at: at.map(str::to_string),
                    ..Default::default()
                },
            )
                .unwrap_or_else(|error| serde_json::json!({"schema":"arc-forge-view/1","availability":"unavailable","diagnostic":error.to_string()})));
        }
        Ok(report)
    }
}

/// Replay a change's ledger up to and including `event_id`, answering
/// "what did an actor see at this point?". Relations and landings recorded
/// after that point do not join the replay, so a landing completed later
/// neither closes the change nor holds it pending. Rejects an event ID absent from
/// this change's ledger.
pub(crate) fn reduce_at(store: &Store, change_id: &str, event_id: &str) -> Result<ChangeState> {
    let events = store.load_events(change_id)?;
    let position = events
        .iter()
        .position(|event| event.event_id == event_id)
        .with_context(|| format!("unknown event {event_id:?} in {change_id}"))?;
    let prefix = &events[..=position];
    let mut state = store.project_state_before(prefix, &store.rewrites()?, event_id)?;
    crate::replica::localize_change(&store.repository_id, prefix, &mut state);
    Ok(state)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArcAlternative {
    pub change_id: String,
    pub slug: String,
    pub status: String,
    pub reason: String,
    pub priority: i32,
}

#[derive(Debug, Serialize)]
pub struct StatusOutput {
    #[serde(flatten)]
    pub report: StatusReport,
    pub suggested_alternatives: Vec<ArcAlternative>,
}

pub(crate) fn dependency_status(
    state: &ChangeState,
    states: &BTreeMap<String, ChangeState>,
) -> status::BlockerStatus {
    let blockers_ready = state
        .blocked_by
        .iter()
        .map(|change_id| dependency_change_status(change_id, states))
        .collect::<Vec<_>>();
    status::BlockerStatus {
        schema: status::BLOCKER_STATUS_SCHEMA,
        blocked: blockers_ready.iter().any(|blocker| !blocker.integrated),
        blockers_ready,
    }
}

const WEDGED_DEPENDENCY_RECOVERY: &str =
    "prerequisite closed without integration: clear or retarget with arc metadata";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupersessionResolution {
    Integrated,
    Wedged,
}

fn dependency_change_status(
    change_id: &str,
    states: &BTreeMap<String, ChangeState>,
) -> status::DependencyChangeStatus {
    let Some(blocker) = states.get(change_id) else {
        return status::DependencyChangeStatus {
            change_id: change_id.into(),
            slug: change_id.into(),
            status: "missing".into(),
            integrated: false,
            recovery: None,
        };
    };

    match blocker.closure.as_ref().map(|closure| closure.outcome) {
        Some(Closure::Integrated) => status::DependencyChangeStatus {
            change_id: change_id.into(),
            slug: blocker.slug.clone(),
            status: "integrated".into(),
            integrated: true,
            recovery: None,
        },
        Some(Closure::Superseded)
            if resolve_supersession(change_id, states, &BTreeSet::new())
                == SupersessionResolution::Integrated =>
        {
            status::DependencyChangeStatus {
                change_id: change_id.into(),
                slug: blocker.slug.clone(),
                status: "superseded-integrated".into(),
                integrated: true,
                recovery: None,
            }
        }
        Some(Closure::Abandoned) | Some(Closure::Superseded) => status::DependencyChangeStatus {
            change_id: change_id.into(),
            slug: blocker.slug.clone(),
            status: "wedged".into(),
            integrated: false,
            recovery: Some(WEDGED_DEPENDENCY_RECOVERY.into()),
        },
        None => status::DependencyChangeStatus {
            change_id: change_id.into(),
            slug: blocker.slug.clone(),
            status: "open".into(),
            integrated: false,
            recovery: None,
        },
    }
}

pub(crate) fn dependency_integrated_with_projection(
    change_id: &str,
    states: &BTreeMap<String, ChangeState>,
    projected: &BTreeSet<String>,
) -> bool {
    resolve_supersession(change_id, states, projected) == SupersessionResolution::Integrated
}

fn resolve_supersession(
    change_id: &str,
    states: &BTreeMap<String, ChangeState>,
    projected: &BTreeSet<String>,
) -> SupersessionResolution {
    let mut current = change_id;
    let mut visited = BTreeSet::new();

    loop {
        if !visited.insert(current) {
            return SupersessionResolution::Wedged;
        }
        let Some(state) = states.get(current) else {
            return SupersessionResolution::Wedged;
        };
        if projected.contains(current) {
            return SupersessionResolution::Integrated;
        }
        let Some(closure) = &state.closure else {
            return SupersessionResolution::Wedged;
        };
        match closure.outcome {
            Closure::Integrated => return SupersessionResolution::Integrated,
            Closure::Abandoned => return SupersessionResolution::Wedged,
            Closure::Superseded => match closure.superseded_by.as_deref() {
                Some(successor) => current = successor,
                None => return SupersessionResolution::Wedged,
            },
        }
    }
}

pub(crate) fn changes_blocked_by(
    change_id: &str,
    states: &BTreeMap<String, ChangeState>,
) -> Vec<String> {
    states
        .values()
        .filter(|candidate| candidate.blocked_by.iter().any(|id| id == change_id))
        .map(|candidate| candidate.change_id.clone())
        .collect()
}

pub(crate) fn find_unblocked_changes(
    current_change_id: &str,
    states: &BTreeMap<String, ChangeState>,
) -> Vec<ArcAlternative> {
    let mut candidates = states
        .values()
        .filter(|candidate| {
            candidate.change_id != current_change_id
                && !candidate.is_closed()
                && candidate.holds.is_empty()
                && !dependency_status(candidate, states).blocked
                && candidate.claim.as_ref().is_none_or(|claim| {
                    let timing = state::claim_timing_at(claim, chrono::Utc::now());
                    !timing.active || timing.stale
                })
        })
        .map(|candidate| ArcAlternative {
            change_id: candidate.change_id.clone(),
            slug: candidate.slug.clone(),
            status: "open".into(),
            reason: if candidate.blocked_by.is_empty() {
                "no blockers, independent work".into()
            } else {
                "all blockers integrated, ready to work".into()
            },
            priority: candidate.priority,
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        b.priority.cmp(&a.priority).then_with(|| {
            states[&a.change_id]
                .opened_at
                .cmp(&states[&b.change_id].opened_at)
        })
    });
    candidates
}

pub fn read_body(body: Option<String>, body_file: Option<String>) -> Result<String> {
    let text = match (body, body_file) {
        (Some(b), None) => b,
        (None, Some(f)) if f == "-" => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
        (None, Some(f)) => {
            std::fs::read_to_string(&f).with_context(|| format!("cannot read body file {f}"))?
        }
        (None, None) => bail!("provide --body or --body-file (use '-' for stdin)"),
        (Some(_), Some(_)) => bail!("--body and --body-file are mutually exclusive"),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("body is empty");
    }
    Ok(trimmed.to_string())
}

pub fn read_body_file_verbatim(path: &str) -> Result<String> {
    if path == "-" {
        let mut body = String::new();
        std::io::stdin().read_to_string(&mut body)?;
        Ok(body)
    } else {
        std::fs::read_to_string(path).with_context(|| format!("cannot read body file {path}"))
    }
}

/// The permission bits `write_atomically` gives the file it publishes.
pub enum FileMode {
    /// A file being created: the bits are requested and the umask applies.
    Create(u32),
    /// A file being replaced: exactly these bits, whatever the umask.
    Keep(u32),
}

/// Replace `path` with `contents` so a reader sees the old file or the new
/// one and never a partial write. The bytes go to a sibling temporary file
/// given `mode`, are synced, and are renamed over `path`; the directory is
/// synced after. The rename is the commit point: a failure before it leaves
/// `path` as it was, and a failure after it (opening or syncing the
/// directory) is reported with the new contents already in place but not
/// yet known durable. The temporary file is removed either way.
pub fn write_atomically(path: &Path, contents: &[u8], mode: FileMode) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let (create_mode, exact_mode) = match mode {
        FileMode::Create(bits) => (bits, None),
        FileMode::Keep(bits) => (0o600, Some(bits)),
    };

    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    let name = path
        .file_name()
        .with_context(|| format!("{} names no file", path.display()))?;
    let temp = parent.join(format!(
        ".{}-{}.tmp",
        name.to_string_lossy(),
        crate::ids::new_identifier()
    ));
    let publish = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(create_mode)
            .open(&temp)
            .with_context(|| format!("cannot create {}", temp.display()))?;
        if let Some(bits) = exact_mode {
            file.set_permissions(std::fs::Permissions::from_mode(bits))
                .with_context(|| format!("cannot set the mode of {}", temp.display()))?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
            .with_context(|| format!("cannot publish {}", path.display()))?;
        std::fs::File::open(parent)
            .with_context(|| format!("cannot open {}", parent.display()))?
            .sync_all()
            .with_context(|| format!("cannot sync {}", parent.display()))?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&temp);
    publish
}

/// Parse a positive duration exactly in milliseconds, rejecting lost precision and overflow.
pub fn parse_duration_ms(raw: &str) -> Result<u64> {
    let (number, scale) = [("ms", 1_u64), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)]
        .into_iter()
        .find_map(|(unit, scale)| raw.strip_suffix(unit).map(|number| (number, scale)))
        .context("duration needs ms, s, m or h units")?;
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || (number.contains('.') && fraction.is_empty())
    {
        bail!("duration must be a positive decimal with units");
    }
    let mut ms = whole
        .parse::<u64>()?
        .checked_mul(scale)
        .context("duration overflow")?;
    if !fraction.is_empty() {
        let divisor = 10_u64
            .checked_pow(u32::try_from(fraction.len())?)
            .context("duration precision overflow")?;
        let part = fraction
            .parse::<u64>()?
            .checked_mul(scale)
            .context("duration overflow")?;
        if part % divisor != 0 {
            bail!("duration must resolve to whole milliseconds");
        }
        ms = ms
            .checked_add(part / divisor)
            .context("duration overflow")?;
    }
    if ms == 0 {
        bail!("duration must be positive");
    }
    Ok(ms)
}

pub fn parse_duration(raw: &str) -> Result<u64> {
    let Some((suffix_index, suffix)) = raw.char_indices().last() else {
        bail!("duration is empty; expected a positive integer followed by s, m, or h");
    };
    let number = &raw[..suffix_index];
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("invalid duration {raw:?}; expected a positive integer followed by s, m, or h");
    }
    let value: u64 = number
        .parse()
        .with_context(|| format!("invalid duration {raw:?}"))?;
    if value == 0 {
        bail!("duration must be positive");
    }
    let multiplier = match suffix {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        _ => bail!("invalid duration {raw:?}; expected an s, m, or h suffix"),
    };
    value
        .checked_mul(multiplier)
        .filter(|seconds| *seconds <= i64::MAX as u64)
        .context("duration is too large")
}

/// A duration in the units `parse_duration` reads: hours and minutes, with
/// seconds kept below an hour where they still matter to a reader.
pub(crate) fn format_duration(seconds: u64) -> String {
    if seconds == 0 {
        return "0s".into();
    }
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    let mut out = String::new();
    if hours > 0 {
        out.push_str(&format!("{hours}h"));
    }
    if minutes > 0 {
        out.push_str(&format!("{minutes}m"));
    }
    if secs > 0 && hours == 0 {
        out.push_str(&format!("{secs}s"));
    }
    out
}

#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub enum ListFormat {
    #[default]
    Default,
    Wide,
    Compact,
    Json,
}

pub struct QueryArgs {
    pub forge: Option<String>,
    pub status: Option<String>,
    pub target: Option<String>,
    pub tags: Vec<String>,
    pub verdict: Option<Verdict>,
    pub actor: Option<String>,
    pub harness: Option<String>,
    /// Only changes carrying an undischarged review obligation.
    pub debt: bool,
    /// With `debt`, only obligations whose effective importance is one of these ranks.
    pub debt_importance: Vec<DebtImportance>,
    /// With `debt`, only obligations whose effective importance is at least this rank.
    pub debt_min_importance: Option<DebtImportance>,
    /// Only changes whose gating approval is still owed corroboration.
    pub provisional: bool,
    pub json: bool,
}

// A message joined with the change it belongs to, for the `messages` query.
#[derive(Debug, Serialize)]
struct MessageView<'a> {
    change_id: &'a str,
    event_id: &'a str,
    event_type: &'static str,
    message_type: MessageType,
    severity: MessageSeverity,
    summary: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery: Option<&'a crate::forge_round_trip::ForgeDelivery>,
    actor: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<&'a str>,
    created_at: chrono::DateTime<chrono::Utc>,
}

struct ImportEventPlan {
    new_events: Vec<String>,
    skipped_events: Vec<String>,
    conflicts: Vec<String>,
}

pub struct AnchorArgs {
    pub path: Option<String>,
    pub side: Side,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
    pub context: Option<String>,
}

pub struct ForgeLinkArgs {
    pub observation: Option<String>,
    pub json: bool,
    pub pr_number: Option<u64>,
    pub url: Option<String>,
    pub base_repo: Option<String>,
    pub base_ref: Option<String>,
    pub head_repo: Option<String>,
    pub head_ref: Option<String>,
    pub head_sha: Option<String>,
}
pub struct ForgeChecksArgs {
    pub pr_head: Option<String>,
    pub state: Option<crate::forge::ForgeCheckState>,
    pub detail: Option<String>,
    pub observation: Option<String>,
    pub link: Option<String>,
    pub json: bool,
}

fn normalize_tags(tags: Vec<String>) -> Result<Vec<String>> {
    let mut normalized = BTreeSet::new();
    for tag in tags {
        let tag = tag.trim();
        if tag.is_empty() || tag.chars().any(char::is_whitespace) {
            bail!("tag must be non-empty and contain no whitespace: {tag:?}");
        }
        normalized.insert(tag.to_string());
    }
    Ok(normalized.into_iter().collect())
}

fn change_status(state: &ChangeState) -> &'static str {
    match state.closure.as_ref().map(|closure| closure.outcome) {
        Some(Closure::Integrated) => "integrated",
        Some(Closure::Abandoned) => "abandoned",
        Some(Closure::Superseded) => "superseded",
        None => "open",
    }
}

fn local_hostname() -> String {
    hostname_or_unknown(hostname::get())
}

fn hostname_or_unknown(hostname: std::io::Result<std::ffi::OsString>) -> String {
    hostname
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".into())
}

#[cfg(test)]
mod tests {

    /// Claim: automatic command-wide sharing is restricted to read-only
    /// commands that render once. Rejects a follower enrolled without its own
    /// invalidation, which could leave later observations stale.
    #[test]
    fn shared_read_commands_only_read_and_never_follow() {
        for command in SHARED_READ_COMMANDS {
            assert!(READ_ONLY_COMMANDS.contains(command), "{command}");
        }
        for follower in ["watch", "events"] {
            assert!(!SHARED_READ_COMMANDS.contains(&follower), "{follower}");
        }
    }
    use super::*;

    #[test]
    fn unreadable_hostname_is_the_unknown_host_fact() {
        assert_eq!(
            hostname_or_unknown(Err(std::io::Error::other("unreadable"))),
            "unknown"
        );
        assert_eq!(hostname_or_unknown(Ok("build-host".into())), "build-host");
    }
    use chrono::Utc;

    fn change(id: &str, blocked_by: &[&str], closure: Option<Closure>) -> ChangeState {
        ChangeState {
            milestone_review_rounds: None,
            review_round_origin: Default::default(),
            review_rounds: None,
            review_rounds_unlimited: false,
            review_rounds_override: None,
            guard_decisions: Vec::new(),
            correction_reports: Vec::new(),
            final_round_max_lines: None,
            milestone_final_round_max_lines: None,
            budget_raises: Vec::new(),
            budget_suspensions: Vec::new(),
            rewrites: Default::default(),
            direct_executions: BTreeMap::new(),
            provisional_signature_successors: BTreeMap::new(),
            recovered_falsification_revisions: BTreeSet::new(),
            provisional_integrations: Vec::new(),
            provisional_resolutions: Vec::new(),
            privilege_scope: None,
            review_clearance: Default::default(),
            review_context: None,
            schema: crate::state::CHANGE_STATE_SCHEMA,
            model_attributions: BTreeMap::new(),
            contribution_roles: BTreeMap::new(),
            contribution_role_meta: BTreeMap::new(),
            role_corrections: Vec::new(),
            dirty_tree_waiver: None,
            dangerous: false,
            kept: Vec::new(),
            change_id: id.into(),
            slug: id.trim_end_matches("-id").into(),
            title: id.into(),
            profile: "local".into(),
            iterating: false,
            target_branch: "master".into(),
            branch: format!("arc/{id}"),
            base: "base".into(),
            worktree: None,
            worktree_created: false,
            worktree_owner_token: None,
            branch_created: None,
            checkout_host: None,
            slot: None,
            opened_by: "tester".into(),
            opened_on_behalf_of: None,
            opened_harness: Some("test".into()),
            opened_model: None,
            opened_session: Some("session".into()),
            opened_session_link: None,
            journal_ref: None,
            journal_ref_digest: None,
            from_fork: None,
            inherited_brief_scaffold: None,
            inherited_must_read: Vec::new(),
            blocked_by: blocked_by.iter().map(|id| (*id).into()).collect(),
            tags: Vec::new(),
            assigned_to: None,
            priority: 0,
            opened_at: Utc::now(),
            patchsets: Vec::new(),
            briefs: Vec::new(),
            changelog: None,
            messages: Vec::new(),
            comments: Vec::new(),
            findings: BTreeMap::new(),
            verdicts: Vec::new(),
            external_verdicts: Vec::new(),
            ready_to_send: None,
            audit_verdicts: Vec::new(),
            audit_findings: Default::default(),
            debt: None,
            superseded_debt: None,
            debt_importance_history: Vec::new(),
            blocked_on_stages: Vec::new(),
            verifications: Vec::new(),
            post_integration_verifications: Vec::new(),
            set_aside: Vec::new(),
            verification_runs: Vec::new(),
            lands_with: Vec::new(),
            cross_repo_lands_with: Vec::new(),
            pending_landing: None,
            claim: None,
            retired_claim_ids: BTreeSet::new(),
            holds: BTreeMap::new(),
            forge: crate::forge::ForgeState::default(),
            round_trip: crate::forge_round_trip::RoundTrip::default(),
            closure: closure.map(|outcome| crate::state::ClosureState {
                origin_replica_id: "repo".into(),
                shape: None,
                outcome,
                integration: None,
                source_patchset_id: None,
                source_head: None,
                target_branch: None,
                target_before: None,
                authorization: None,
                external_reference: None,
                integrator: None,
                integrated_commit: None,
                superseded_by: None,
                range_base: None,
                landing: None,
                stage_timings: None,
                correspondence: Vec::new(),
                event_id: "event".into(),
                created_at: Utc::now(),
            }),
        }
    }

    #[test]
    fn projected_prerequisites_follow_successors_but_refuse_missing_and_cycles() {
        let mut original = change("original", &[], Some(Closure::Superseded));
        original.closure.as_mut().unwrap().superseded_by = Some("successor".into());
        let mut states = BTreeMap::from([
            ("original".into(), original),
            ("successor".into(), change("successor", &[], None)),
        ]);
        let projected = BTreeSet::from(["successor".into()]);
        assert!(dependency_integrated_with_projection(
            "original", &states, &projected
        ));
        assert!(!dependency_integrated_with_projection(
            "original",
            &states,
            &BTreeSet::new()
        ));
        states.remove("successor");
        assert!(!dependency_integrated_with_projection(
            "original", &states, &projected
        ));
        let mut successor = change("successor", &[], Some(Closure::Superseded));
        successor.closure.as_mut().unwrap().superseded_by = Some("original".into());
        states.insert("successor".into(), successor);
        assert!(!dependency_integrated_with_projection(
            "original",
            &states,
            &BTreeSet::new()
        ));
    }

    #[test]
    fn find_unblocked_changes_returns_only_open_ready_work() {
        let mut held = change("d-id", &[], None);
        held.holds.insert(
            "01HOLD".into(),
            crate::state::HoldState {
                hold_event_id: "01HOLD".into(),
                reason: "waiting for user".into(),
                held_by: "lead".into(),
                created_at: Utc::now(),
            },
        );
        let states = BTreeMap::from([
            (
                "a-id".into(),
                change("a-id", &[], Some(Closure::Integrated)),
            ),
            ("b-id".into(), change("b-id", &["a-id"], None)),
            ("c-id".into(), change("c-id", &["b-id"], None)),
            ("d-id".into(), held),
            ("e-id".into(), change("e-id", &[], Some(Closure::Abandoned))),
            ("f-id".into(), change("f-id", &[], None)),
        ]);

        let alternatives = find_unblocked_changes("c-id", &states);
        assert_eq!(
            alternatives
                .iter()
                .map(|alternative| alternative.change_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b-id", "f-id"]
        );
        assert_eq!(
            alternatives[0].reason,
            "all blockers integrated, ready to work"
        );
        assert_eq!(alternatives[1].reason, "no blockers, independent work");
    }

    #[test]
    fn ensure_fresh_identity_checks_on_behalf_of_against_subject_session() {
        let base_ctx = |session: Option<&str>, on_behalf_of: Option<&str>| Ctx {
            cwd: PathBuf::from("."),
            reads_only: false,
            actor: "Lead".into(),
            actor_source: ActorSource::Flag,
            operator: None,
            fallback_announced: std::sync::atomic::AtomicBool::new(false),
            harness: Some("pi".into()),
            session: session.map(str::to_string),
            session_link: None,
            model: None,
            model_source: None,
            invoker_attribution: Default::default(),
            subagent_diagnostic: Default::default(),
            subagent_warning_announced: Default::default(),
            model_attribution: Default::default(),
            model_unavailable_announced: Default::default(),
            on_behalf_of: on_behalf_of.map(str::to_string),
            for_partner_repo: false,
            ignored_cross_repo_lands_with: BTreeSet::new(),
        };

        // Subject model matching subject session must be rejected even when recorder session differs.
        let same_as_subject = base_ctx(Some("recorder-sess"), Some("pi:subj-sess:subj-sess"));
        assert!(same_as_subject.ensure_fresh_identity().is_err());

        // Subject model matching recorder session must stay allowed when subject session differs.
        let matches_recorder_only = base_ctx(Some("opus"), Some("claude:subj-sess:opus"));
        assert!(matches_recorder_only.ensure_fresh_identity().is_ok());
    }
}
