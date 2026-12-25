//! Change-worktree context and explicit harness bootstrap helpers.
//!
//! Explicit change references and identity always remain authoritative. This
//! module infers an omitted reference from the current Git branch or recorded
//! worktree, and provides identity detection as an opt-in fallback enabled by
//! `[identity] detect`.

pub(crate) mod startup;

use crate::commands::{self, Ctx, StatusOutput};
use crate::gitio;
use crate::journal;
use crate::model::{
    ModelAttribution, ModelDisagreement, ModelObservation, ModelProvenance, ModelSource,
    ModelUnavailable, ModelUnavailableKind, ModelUnavailableSource, SessionVerdict,
};
use crate::session_store;
use crate::state::ChangeState;
use crate::status::BriefBaseDrift;
use crate::store::Store;
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Environment variables recognized for opt-in identity detection, in the
/// order one harness's own spellings are tried. Explicit identity always wins
/// over detected values.
///
/// Claude has two spellings: `CLAUDE_CODE_SESSION_ID` is what Claude Code
/// exports into its tool shells, and `CLAUDE_SESSION_ID` is the hand-set
/// form. The hand-set one comes first so a deliberately exported id beats
/// the ambient one. The order between harnesses decides nothing: a harness
/// exports its session id into the environment of the processes it starts,
/// so which harness owns this process is a question for the process
/// ancestry, and a tie it cannot break is reported as ambiguous rather than
/// resolved here.
const HARNESS_ENV: [(&str, &str); 6] = [
    ("ANTIGRAVITY_CONVERSATION_ID", "antigravity"),
    ("CLAUDE_SESSION_ID", "claude"),
    ("CLAUDE_CODE_SESSION_ID", "claude"),
    ("CODEX_THREAD_ID", "codex"),
    ("OPENCODE_SESSION", "opencode"),
    ("PI_SESSION_ID", "pi"),
];

/// A harness that names no session variable of its own. OpenCode's installed
/// versions export none; `OPENCODE_SESSION` is an id a caller sets, read from
/// the variable list like any other. Because the harness itself names no
/// session, a run whose id nobody set is recognized by witnesses it cannot
/// help carrying: `OPENCODE_TERMINAL` in every tool-shell environment, and its
/// own process name in the PPID chain. One label covers both versions — v2 is
/// the same project — and an id nobody set stays unset, which is the honest
/// report rather than a guessed one.
const OPENCODE_COMMS: [&str; 2] = ["opencode", "opencode2"];

/// How far up the PPID chain ancestry detection looks. A harness sits within
/// a few steps of its tool children; the cap keeps a pathological chain
/// bounded rather than trusting it to terminate.
const ANCESTRY_DEPTH: usize = 32;

/// The environment a process was started with, or why it cannot be read: the
/// process is gone or is not this user's to read. Runtime changes to a
/// process's environment do not reach this file, so it holds what the process
/// inherited at exec.
fn process_environ(pid: u32) -> Result<Vec<u8>, String> {
    std::fs::read(format!("/proc/{pid}/environ"))
        .map_err(|error| format!("cannot read the environment of process {pid}: {error}"))
}

/// The parent of `pid`, `None` at the top of the chain, or why `/proc` keeps
/// no answer.
fn parent_pid(pid: u32) -> Result<Option<u32>, String> {
    let path = format!("/proc/{pid}/status");
    let status =
        std::fs::read_to_string(&path).map_err(|error| format!("cannot read {path}: {error}"))?;
    let parent = status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .and_then(|rest| rest.trim().parse::<u32>().ok())
        .ok_or_else(|| format!("{path} names no parent process"))?;
    Ok(Some(parent).filter(|parent| *parent != pid && *parent != 0))
}

/// How far above this process the process that exported `variable` with this
/// exact value sits, where 1 is the immediate parent. A harness exports its
/// session id into the environment of the processes it starts, so the
/// process that put the variable into this chain is the harness that owns
/// this one. The error says why no exporter is established: the chain could
/// not be read, or every ancestor already carried the entry.
fn export_depth(variable: &str, value: &str) -> Result<usize, String> {
    export_depth_in(
        variable,
        value,
        std::process::id(),
        parent_pid,
        process_environ,
    )
}

/// `export_depth` over a chain the caller reads, starting at `start`.
fn export_depth_in(
    variable: &str,
    value: &str,
    start: u32,
    parent_pid: impl Fn(u32) -> Result<Option<u32>, String>,
    process_environ: impl Fn(u32) -> Result<Vec<u8>, String>,
) -> Result<usize, String> {
    let entry = format!("{variable}={value}");
    let mut pid = start;
    for depth in 1..=ANCESTRY_DEPTH {
        let Some(parent) = parent_pid(pid)? else {
            return Err(format!(
                "the process chain ends at process {pid} with every ancestor still carrying {variable}"
            ));
        };
        let environ = process_environ(parent)?;
        let carried = environ
            .split(|byte| *byte == 0)
            .any(|line| line == entry.as_bytes());
        if !carried {
            return Ok(depth);
        }
        pid = parent;
    }
    Err(format!(
        "every one of the {ANCESTRY_DEPTH} nearest ancestors still carries {variable}"
    ))
}

/// Whether the process ancestry carries an OpenCode marker. Reads `/proc`
/// directly, so this is a Linux witness: anywhere else it finds nothing.
fn detect_opencode_ancestry() -> bool {
    let mut pid = std::process::id();
    for _ in 0..ANCESTRY_DEPTH {
        let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
            return false;
        };
        if OPENCODE_COMMS.contains(&comm.trim()) {
            return true;
        }
        match parent_pid(pid) {
            Ok(Some(parent)) => pid = parent,
            Ok(None) | Err(_) => return false,
        }
    }
    false
}

/// Whether OpenCode is detectable without a session variable: positive env
/// evidence first, then ancestry. `OPENCODE_TERMINAL` names a terminal, not a
/// session, and may be absent in headless runs — that is why ancestry exists
/// beside it rather than instead of it.
fn detect_opencode_harness() -> bool {
    if std::env::var("OPENCODE_TERMINAL").is_ok_and(|value| value == "1") {
        return true;
    }
    detect_opencode_ancestry()
}

/// Resolve an explicit change reference or infer one from the current branch
/// and, as a fallback, the current directory's recorded change worktree.
pub fn resolve_change_or_infer(
    store: &Store,
    cwd: &Path,
    maybe_arg: Option<&str>,
) -> Result<String> {
    if let Some(reference) = maybe_arg {
        return store.resolve_change(reference);
    }
    if let Some(change_id) = infer_change(store, cwd)? {
        return Ok(change_id);
    }
    bail!(
        "cannot infer a change from {}; candidates: (none); pass CHANGE explicitly\n{}",
        cwd.display(),
        no_candidate_tip(store)?
    )
}

/// A caller standing outside every recorded worktree has asked a question arc
/// can answer — it just needs to be told which change. Naming the open
/// changes and where each is checked out turns a dead end into the next
/// command; with nothing open at all, the backlog is the honest next step.
fn no_candidate_tip(store: &Store) -> Result<String> {
    let open = open_changes(store)?;
    if open.is_empty() {
        return Ok(
            "tip: no change is open here; `arc catchup` shows the ledger queue and the \
             journal backlog"
                .to_string(),
        );
    }
    let mut tip = String::from("tip: name one of these, or cd to its worktree:");
    for state in &open {
        tip.push_str(&format!(
            "\n  {}  {}",
            state.change_id,
            state.worktree.as_deref().unwrap_or("(no worktree)")
        ));
    }
    Ok(tip)
}

/// The open change this checkout belongs to, matched first by branch and then
/// by recorded worktree. `None` is an answer: a caller may legitimately stand
/// outside every open change, and only a caller that requires one turns that
/// into an error.
pub(crate) fn infer_change(store: &Store, cwd: &Path) -> Result<Option<String>> {
    let states = store.readable_states()?;
    infer_change_in(&states, cwd)
}

/// The open change this checkout belongs to, resolved from already-loaded
/// change states without re-reading the ledger.
pub(crate) fn infer_change_in(
    states: &BTreeMap<String, ChangeState>,
    cwd: &Path,
) -> Result<Option<String>> {
    let open: Vec<&ChangeState> = states.values().filter(|state| !state.is_closed()).collect();
    if let Some(branch) = gitio::current_branch(cwd)? {
        let matches = open
            .iter()
            .copied()
            .filter(|state| state.branch == branch)
            .collect::<Vec<_>>();
        match matches.as_slice() {
            [state] => return Ok(Some(state.change_id.clone())),
            [] => {}
            _ => ambiguous(cwd, &matches)?,
        }
    }

    let cwd = canonical_or_owned(cwd);
    let matches = open
        .iter()
        .copied()
        .filter(|state| {
            state
                .worktree
                .as_deref()
                .map(PathBuf::from)
                .map(|path| canonical_or_owned(&path))
                .is_some_and(|worktree| cwd.starts_with(worktree))
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [state] => Ok(Some(state.change_id.clone())),
        [] => Ok(None),
        _ => ambiguous(&cwd, &matches),
    }
}

fn open_changes(store: &Store) -> Result<Vec<ChangeState>> {
    let states = store.readable_states()?;
    Ok(states
        .into_values()
        .filter(|state| !state.is_closed())
        .collect())
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn ambiguous<T>(cwd: &Path, matches: &[&ChangeState]) -> Result<T> {
    bail!(
        "cannot infer a unique change from {}; candidates: {}; pass CHANGE explicitly",
        cwd.display(),
        matches
            .iter()
            .map(|state| state.change_id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// A session id detected from the environment, with what the harness's own
/// store said about it.
pub struct DetectedSession {
    pub id: String,
    /// The store's answer for `id`, with why it fell short of corroboration.
    /// Most events carry nothing else about who wrote them, so whether the
    /// store knows the id is part of the identity report rather than a fact
    /// inferred later from a missing model.
    pub verdict: SessionVerdict,
}

pub struct DetectedIdentity {
    pub harness: String,
    /// A harness recognized without its cooperation carries no session id;
    /// `None` reports that honestly where an empty string would fabricate a
    /// record.
    pub session: Option<DetectedSession>,
    pub model: Option<String>,
    pub model_observation: Option<ModelObservation>,
    /// Why no model is named, where the store or live environment answered
    /// without one. `None` beside an absent model means the model was never
    /// asked for.
    pub model_unavailable: Option<ModelUnavailable>,
    /// Subagent lineage diagnostic when unfinished children or unreadable
    /// subagent lineage withheld parent attribution.
    pub subagent_diagnostic: Option<String>,
    /// Structured store coverage reported by tapes during session lookup.
    pub lookup_coverage: Vec<agent_tapes_core::LookupCoverage>,
}

/// One harness's session variable, as this process carries it.
pub struct SessionClaim {
    pub harness: &'static str,
    pub variable: &'static str,
    pub session: String,
}

/// What identity detection found.
pub enum Detection {
    /// One harness owns this process, or stands alone in it.
    Resolved(Box<DetectedIdentity>),
    /// Several harnesses' session variables are set and the ancestry names no
    /// single owner. Recording nothing is the honest answer: picking one by
    /// list position would attribute the work to a thread that may only have
    /// been supervising.
    Ambiguous(Ambiguity),
    /// No harness evidence at all.
    None,
}

/// Several harnesses' claims on one process, and why the ancestry could not
/// choose between them.
pub struct Ambiguity {
    pub claims: Vec<SessionClaim>,
    /// Each claim whose ancestry could not be established, as `VARIABLE:
    /// cause`. Empty when the ancestry read cleanly and the claims tied.
    pub unread: Vec<String>,
}

/// The session variable each harness present in this process exports, in the
/// order its own spellings are tried. One harness contributes one claim
/// however many spellings it carries.
fn session_claims() -> Vec<SessionClaim> {
    let mut claims: Vec<SessionClaim> = Vec::new();
    for (variable, harness) in HARNESS_ENV {
        let Some(value) = std::env::var_os(variable) else {
            continue;
        };
        let session = value.to_string_lossy().into_owned();
        if session.is_empty() || claims.iter().any(|claim| claim.harness == harness) {
            continue;
        }
        claims.push(SessionClaim {
            harness,
            variable,
            session,
        });
    }
    claims
}

pub fn detect_identity() -> Detection {
    let claims = session_claims();
    match claims.as_slice() {
        [] => opencode_witness(),
        [claim] => Detection::Resolved(Box::new(resolved(claim.harness, &claim.session))),
        _ => {
            let origins = claims
                .iter()
                .map(|claim| export_depth(claim.variable, &claim.session))
                .collect::<Vec<_>>();
            match owner_by_ancestry(&claims, &origins) {
                Ok(claim) => Detection::Resolved(Box::new(resolved(claim.harness, &claim.session))),
                Err(unread) => Detection::Ambiguous(Ambiguity { claims, unread }),
            }
        }
    }
}

/// The claim whose exporter sits nearest this process. A chain that cannot
/// be read is not evidence of distance: an unknown origin could sit nearer
/// than every known one, so it leaves ownership undecided rather than losing
/// by default, and the error names each such claim's cause. A tie between
/// readable origins is an error with no cause to name.
fn owner_by_ancestry<'a>(
    claims: &'a [SessionClaim],
    origins: &[Result<usize, String>],
) -> Result<&'a SessionClaim, Vec<String>> {
    let unread = claims
        .iter()
        .zip(origins)
        .filter_map(|(claim, origin)| {
            origin
                .as_ref()
                .err()
                .map(|cause| format!("{}: {cause}", claim.variable))
        })
        .collect::<Vec<_>>();
    if !unread.is_empty() {
        return Err(unread);
    }
    let nearest = origins
        .iter()
        .flatten()
        .min()
        .copied()
        .expect("claims exist and every origin is known");
    let mut winners = claims
        .iter()
        .zip(origins)
        .filter(|(_, origin)| origin.as_ref().ok() == Some(&nearest));
    let owner = winners.next().expect("the minimum has a claim").0;
    if winners.next().is_some() {
        return Err(Vec::new());
    }
    Ok(owner)
}

/// A harness recognized without a session variable: OpenCode v2 exports none,
/// so it is known by `OPENCODE_TERMINAL` or by its own process name in the
/// PPID chain.
fn opencode_witness() -> Detection {
    if detect_opencode_harness() {
        return Detection::Resolved(Box::new(DetectedIdentity {
            harness: "opencode".to_string(),
            session: None,
            model: None,
            model_observation: None,
            model_unavailable: None,
            subagent_diagnostic: None,
            lookup_coverage: Vec::new(),
        }));
    }
    Detection::None
}

/// The store's and the live values' answer for one session. A recorded model
/// that is a placeholder or a session id names no model, so it is reported
/// unavailable with the value it names, and no observation carries it.
fn resolved(harness: &str, session: &str) -> DetectedIdentity {
    let (
        verdict,
        mut model,
        mut model_observation,
        mut model_unavailable,
        subagent_diagnostic,
        lookup_coverage,
    ) = match session_store::session_identity(harness, session) {
        session_store::SessionIdentity::Named { model, observation } => (
            SessionVerdict::Corroborated,
            Some(model),
            observation,
            None,
            None,
            Vec::new(),
        ),
        session_store::SessionIdentity::Unnamed(reason) => {
            let line = reason.line();
            let subagent = matches!(reason, session_store::ModelUnavailable::SubagentActivity(_))
                .then(|| line.clone());
            let kind = match &reason {
                session_store::ModelUnavailable::NotRecorded => ModelUnavailableKind::NotRecorded,
                session_store::ModelUnavailable::NotRecordedAfterWait => {
                    ModelUnavailableKind::NotRecordedAfterWait
                }
                session_store::ModelUnavailable::SubagentActivity(_) => {
                    ModelUnavailableKind::SubagentActivity
                }
                session_store::ModelUnavailable::ModelScanLimit => ModelUnavailableKind::ScanLimit,
                session_store::ModelUnavailable::OutsideRead => ModelUnavailableKind::OutsideRead,
            };
            (
                SessionVerdict::Corroborated,
                None,
                None,
                Some(ModelUnavailable {
                    kind,
                    source: ModelUnavailableSource::Recording,
                    reason: session_store::bounded_reason(&line),
                    harness: Some(harness.to_string()),
                    lookup_coverage: None,
                }),
                subagent,
                Vec::new(),
            )
        }
        session_store::SessionIdentity::NoRecording { reason, coverage } => {
            let kind = if session_store::has_store(harness) {
                ModelUnavailableKind::NoRecording
            } else {
                ModelUnavailableKind::NoStore
            };
            (
                SessionVerdict::Uncorroborated(reason.clone()),
                None,
                None,
                Some(ModelUnavailable {
                    kind,
                    source: ModelUnavailableSource::SessionStore,
                    reason: session_store::bounded_reason(&reason),
                    harness: Some(harness.to_string()),
                    lookup_coverage: None,
                }),
                None,
                coverage,
            )
        }
        session_store::SessionIdentity::Unresolved { reason, coverage } => {
            let subagent = reason
                .starts_with("cannot read the recording's subagent lineage:")
                .then(|| {
                    format!(
                        "{reason}; declare explicitly with --model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as declared, not observed)"
                    )
                });
            let formatted_coverage = session_store::format_lookup_coverage(&coverage);
            (
                SessionVerdict::Unresolved(reason.clone()),
                None,
                None,
                Some(ModelUnavailable {
                    kind: ModelUnavailableKind::LookupUnresolved,
                    source: ModelUnavailableSource::SessionStore,
                    reason: session_store::bounded_reason(&reason),
                    harness: Some(harness.to_string()),
                    lookup_coverage: formatted_coverage,
                }),
                subagent,
                coverage,
            )
        }
    };
    if let Some(recorded) = model.take() {
        match crate::coordinate::model_defect(&recorded, Some(session)) {
            None => model = Some(recorded),
            Some(defect) => {
                model_observation = None;
                model_unavailable = Some(ModelUnavailable {
                    kind: ModelUnavailableKind::DefectiveModel,
                    source: ModelUnavailableSource::Recording,
                    reason: session_store::bounded_reason(&format!(
                        "the recording names {recorded:?} where a model belongs; {}",
                        defect.reason()
                    )),
                    harness: Some(harness.to_string()),
                    lookup_coverage: None,
                });
            }
        }
    }
    match live_pi_model(harness, session) {
        Ok(Some(live)) => {
            model = Some(live);
            model_unavailable = None;
        }
        Ok(None) => {}
        // The turn in flight is unreadable, so the recording's newest model
        // may belong to an earlier turn: none is named, and the cause is.
        Err(cause) => {
            model = None;
            model_observation = None;
            let joined = match model_unavailable {
                Some(previous) => format!("{}; {cause}", previous.env_line()),
                None => format!(
                    "{cause}; the live model cannot be read and the recording may predate the turn in flight"
                ),
            };
            model_unavailable = Some(ModelUnavailable {
                kind: ModelUnavailableKind::LiveEnvUnreadable,
                source: ModelUnavailableSource::LiveEnv,
                reason: session_store::bounded_reason(&joined),
                harness: Some(harness.to_string()),
                lookup_coverage: None,
            });
        }
    }
    DetectedIdentity {
        harness: harness.to_string(),
        session: Some(DetectedSession {
            id: session.to_string(),
            verdict,
        }),
        model,
        model_observation,
        model_unavailable,
        subagent_diagnostic,
        lookup_coverage,
    }
}

/// Resolve one write's declaration and compare it with the acting store,
/// returning any subagent lineage diagnostic that withheld parent attribution.
pub fn resolve_model_with_subagent_diagnostic(
    declared: Option<&str>,
    source: Option<ModelSource>,
    harness: Option<&str>,
    session: Option<&str>,
) -> (ModelAttribution, Option<String>) {
    let mut detected = match (harness, session) {
        (Some(harness), Some(session)) => Some(resolved(harness, session)),
        _ => None,
    };
    let diagnostic = detected
        .as_mut()
        .and_then(|identity| identity.subagent_diagnostic.take());
    (model_attribution(declared, source, detected), diagnostic)
}

/// Attach one observed identity to a declaration without reading the store.
/// The store's verdict on the identity's session travels with it, so a write
/// records that verdict whether the session was detected or declared.
pub fn model_attribution(
    declared: Option<&str>,
    source: Option<ModelSource>,
    detected: Option<DetectedIdentity>,
) -> ModelAttribution {
    let session_verdict = detected
        .as_ref()
        .and_then(|identity| identity.session.as_ref())
        .map(|session| session.verdict.clone());
    let observed = detected
        .as_ref()
        .and_then(|identity| identity.model.clone());
    let store_model = detected
        .as_ref()
        .and_then(|identity| identity.model_observation.as_ref())
        .map(|observation| observation.observed.as_str())
        .or(observed.as_deref());
    let disagreement = match (declared, store_model) {
        (Some(declared), Some(observed)) if declared != observed => Some(ModelDisagreement {
            declared: declared.to_string(),
            observed: observed.to_string(),
        }),
        _ => None,
    };
    let model = declared.map(str::to_string).or(observed);
    let model_source = if declared.is_some() {
        source
    } else {
        detected
            .as_ref()
            .and_then(|identity| identity.model.as_ref())
            .map(|_| ModelSource::Resolved)
    };
    let model_unavailable = if model.is_none() {
        detected
            .as_ref()
            .and_then(|identity| identity.model_unavailable.clone())
    } else {
        None
    };
    ModelAttribution {
        model,
        provenance: ModelProvenance {
            recorder_model: None,
            model_source,
            model_observation: detected.and_then(|identity| identity.model_observation),
            model_disagreement: disagreement,
            model_unavailable,
        },
        session_verdict,
    }
}

/// The model Pi's live values name for the acting session, when `PI_SESSION_ID`
/// is the one being recorded. Pi re-sets `PI_MODEL` and `PI_REASONING_LEVEL`
/// for every tool call, so they describe the turn in flight; the recording is
/// the fallback. A reasoning level without a live model says nothing about
/// which model it belongs to, so the recording answers both then, and so it
/// does when the live value is a placeholder or a session id. A value that is
/// set but not Unicode is an error rather than an absence: the live turn
/// exists and cannot be read.
fn live_pi_model(harness: &str, session: &str) -> Result<Option<String>, String> {
    if harness != "pi" {
        return Ok(None);
    }
    if live_var("PI_SESSION_ID")?.as_deref() != Some(session) {
        return Ok(None);
    }
    let Some(model) = live_var("PI_MODEL")?
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
    else {
        return Ok(None);
    };
    let live = match live_var("PI_REASONING_LEVEL")? {
        Some(level) if !level.trim().is_empty() => format!("{model}#{}", level.trim()),
        _ => model,
    };
    Ok(crate::coordinate::model_defect(&live, Some(session))
        .is_none()
        .then_some(live))
}

/// One live variable: `None` when unset, an error when its bytes are not
/// Unicode.
fn live_var(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid Unicode")),
    }
}

const EXPORT_TEMPLATE: &str = concat!(
    "# export ARC_HARNESS=<antigravity|claude|codex|opencode|pi> ARC_SESSION=<session-id>",
    " ARC_SESSION_LINK=<url>"
);

/// Every identity value `arc env` establishes or clears.
const IDENTITY_VARIABLES: &str = "ARC_HARNESS ARC_SESSION ARC_MODEL ARC_SESSION_LINK";

fn claude_session_link() -> Option<String> {
    let id = std::env::var("CLAUDE_CODE_BRIDGE_SESSION_ID").ok()?;
    let suffix = id.strip_prefix("session_")?;
    if suffix.is_empty()
        || !suffix
            .split('_')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    {
        return None;
    }
    // Claude Code selects the Remote Control host from markers in its bridge session id.
    let host = if id.contains("_staging_") {
        "https://claude-ai.staging.ant.dev"
    } else if id.contains("_local_") {
        "http://localhost:4000"
    } else {
        "https://claude.ai"
    };
    Some(format!("{host}/code/{id}"))
}

pub fn print_env() -> i32 {
    println!("# arc build: {}", build_revision().label());
    println!("# arc audit: declare the auditor with --actor or ARC_ACTOR, or use --record-undischarged for an assumed identity. See arc audit --help.");
    let identity = match detect_identity() {
        Detection::Resolved(identity) => *identity,
        Detection::Ambiguous(ambiguity) => {
            println!("{EXPORT_TEMPLATE}");
            println!(
                "# ambiguous: {}",
                crate::render::one_line(&ambiguity_line(&ambiguity))
            );
            println!("unset {IDENTITY_VARIABLES}");
            return 1;
        }
        Detection::None => {
            println!("{EXPORT_TEMPLATE}");
            println!("unset {IDENTITY_VARIABLES}");
            return 1;
        }
    };
    let Some(session) = identity.session else {
        // The harness resolved without its cooperation, so the session id was
        // never reachable. The export line is real and eval-able; the comment
        // carries the report a full-detection run would not need.
        println!("export ARC_HARNESS={}", shell_quote(&identity.harness));
        println!("unset ARC_SESSION ARC_MODEL ARC_SESSION_LINK");
        println!(
            "# export ARC_SESSION=<session-id>  # unavailable: {} does not \
             export a session variable; set it by hand",
            identity.harness
        );
        return 0;
    };
    println!(
        "export ARC_HARNESS={} ARC_SESSION={}",
        shell_quote(&identity.harness),
        shell_quote(&session.id)
    );
    println!("unset ARC_MODEL");
    if let Some(model) = &identity.model {
        println!(
            "# model: {}",
            crate::render::one_line(&crate::coordinate::display_model(
                None,
                Some(model),
                Some(&session.id),
                crate::coordinate::ModelStyle::Coordinate
            ))
        );
    }
    if let Some(observation) = &identity.model_observation {
        println!(
            "# {}",
            crate::render::one_line(&observation.line(Some(&session.id)))
        );
    }
    if let Some(unavailable) = &identity.model_unavailable {
        let line = identity
            .subagent_diagnostic
            .as_deref()
            .filter(|_| unavailable.kind == ModelUnavailableKind::SubagentActivity)
            .map(str::to_owned)
            .unwrap_or_else(|| unavailable.env_line());
        println!(
            "# export ARC_MODEL=<model[#effort]>  # unavailable: {}",
            crate::render::one_line(&line)
        );
    }
    let claude_link = (identity.harness == "claude")
        .then(claude_session_link)
        .flatten();
    match crate::host::t3::t3_env_session_link() {
        crate::host::t3::T3EnvSessionLink::Resolved { link } => {
            println!("export ARC_SESSION_LINK={}", shell_quote(&link));
            if let Some(claude_link) = claude_link {
                println!(
                    "# claude remote control link: {}",
                    crate::render::one_line(&claude_link)
                );
            }
        }
        crate::host::t3::T3EnvSessionLink::UnknownEnvironment { thread_id } => {
            println!(
                "# t3 thread {} seen; environment unknown, link not recorded",
                crate::render::one_line(&thread_id)
            );
            match claude_link {
                Some(link) => println!("export ARC_SESSION_LINK={}", shell_quote(&link)),
                None => println!("unset ARC_SESSION_LINK"),
            }
        }
        crate::host::t3::T3EnvSessionLink::Absent => match claude_link {
            Some(link) => println!("export ARC_SESSION_LINK={}", shell_quote(&link)),
            None => println!("unset ARC_SESSION_LINK"),
        },
    }
    println!(
        "# {}",
        session_resolution_line(&identity.harness, &session.verdict)
    );
    if matches!(session.verdict, SessionVerdict::Unresolved(_)) {
        if let Some(summary) = session_store::format_lookup_coverage(&identity.lookup_coverage) {
            println!("# lookup coverage: {summary}");
        }
    }
    0
}

/// Name every harness whose session variable this process carries, so an
/// operator can see which variables to unset or override, and what kept the
/// ancestry from choosing among them.
fn ambiguity_line(ambiguity: &Ambiguity) -> String {
    let claims = ambiguity_report(&ambiguity.claims);
    if ambiguity.unread.is_empty() {
        return format!("{claims}; set ARC_HARNESS and ARC_SESSION by hand");
    }
    format!(
        "{claims}; the process ancestry cannot decide it ({}); set ARC_HARNESS and ARC_SESSION by hand",
        ambiguity.unread.join("; ")
    )
}

fn ambiguity_report(claims: &[SessionClaim]) -> String {
    let named = claims
        .iter()
        .map(|claim| format!("{} ({})", claim.variable, claim.harness))
        .collect::<Vec<_>>();
    match named.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// What `arc env` says about a detected session's backing. The store is
/// asked once, at detection time, so this is a fact the report carries rather
/// than something a caller infers from an absent model. An unresolved lookup
/// names its reason, so it never reads as a recording the store lacks.
fn session_resolution_line(harness: &str, verdict: &SessionVerdict) -> String {
    match verdict {
        SessionVerdict::Corroborated => format!(
            "session corroborated: the {harness} session store resolved a recording for this id"
        ),
        SessionVerdict::Uncorroborated(_) => format!(
            "session uncorroborated: the {harness} session store resolved no recording for this id"
        ),
        SessionVerdict::Unresolved(reason) => format!(
            "session unresolved: the {harness} session store could not establish whether this id has a readable recording: {reason}"
        ),
    }
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[derive(Serialize)]
struct ResumeOutput {
    schema: &'static str,
    mode: &'static str,
    status: StatusOutput,
    journal: journal::ContextJournal,
}

pub(crate) fn catchup_change(
    ctx: &Ctx,
    reference: &str,
    json: bool,
    get: Option<&str>,
    fields: Option<&str>,
) -> Result<()> {
    let mut store = Store::discover_existing_for_reading(&ctx.cwd)?
        .ok_or_else(|| anyhow::anyhow!("no arc ledger found in this repository"))?;
    if let Ok(top) = gitio::toplevel(&ctx.cwd) {
        store.review_clearance = crate::policy::load(&top)
            .map(|policy| policy.policy.review_clearance)
            .unwrap_or(crate::policy::ReviewClearance::Assessed);
    }
    let change_id = store.resolve_change(reference)?;
    let (_, state) = ctx.load_state(&store, &change_id)?;
    let status = commands::status_output(ctx, &store, &state)?;
    let journal =
        journal::context_for_change(ctx, &store, &state, status.report.current_head.as_deref())?;

    if json || get.is_some() || fields.is_some() {
        commands::print_projected(
            serde_json::to_value(ResumeOutput {
                schema: "arc-resume/8",
                mode: "change",
                status,
                journal,
            })?,
            get,
            fields,
        )?;
        return Ok(());
    }

    if let Some(link) = crate::host::t3::current_t3_session_link(ctx.session_link.as_deref()) {
        let thread_handoffs = journal::unconsumed_thread_handoffs(&ctx.cwd, &link);
        for (file, heading) in thread_handoffs.iter().take(3) {
            match heading.as_deref().filter(|h| !h.trim().is_empty()) {
                Some(title) => println!("Handoff [this thread]: {file}  {title}"),
                None => println!("Handoff [this thread]: {file}"),
            }
            println!("  read: arc journal show {file}");
        }
    }

    let report = &status.report;
    let patchset = report
        .latest_patchset
        .as_ref()
        .map_or("none", |p| p.id.as_str());
    let stage = report
        .claim
        .as_ref()
        .map_or("unclaimed", |claim| claim.stage.as_str());
    let mut what_parts = vec![
        format!(
            "{} ({})",
            crate::render::one_line(&state.title),
            state.change_id
        ),
        format!("target {}", state.target_branch),
    ];
    if let Some(jref) = state.journal_ref.as_deref() {
        what_parts.push(format!("journal {jref}"));
    }
    if let Some(plan) = state.latest_brief().and_then(|b| b.plan_source.as_ref()) {
        what_parts.push(format!("plan {}#{}", plan.filename, plan.slice));
    }
    what_parts.push(format!("patchset {patchset}"));
    what_parts.push(format!("stage {stage}"));
    println!("What: {}", what_parts.join("; "));

    let head = report
        .current_head
        .as_deref()
        .map(crate::render::short_sha)
        .unwrap_or_else(|| "none".to_string());
    let drift = match (
        report.latest_patchset.as_ref(),
        report.head_matches_latest_patchset,
    ) {
        (None, _) => "no patchset",
        (Some(_), true) => "matches patchset",
        (Some(_), false) => "moved past patchset",
    };
    let wt_path = report.worktree.as_deref().unwrap_or("none");
    let wt_clean = match report.worktree_dirty {
        Some(true) => "dirty",
        Some(false) => "clean",
        None => "unknown",
    };
    let active_thread_delegates =
        if state.closure.is_none() && report.worktree_dirty == Some(true) && report.claim.is_none()
        {
            let from_report = report
                .t3_delegates
                .as_ref()
                .map_or(0, |advisory| advisory.running_count);
            if from_report > 0 {
                from_report
            } else {
                crate::host::t3::running_delegate_count_for_change_or_thread(
                    ctx.session_link.as_deref(),
                    &state,
                )
            }
        } else {
            0
        };
    let claim = match &report.claim {
        Some(claim) => format!(
            "{} via {}/{} ({})",
            claim.owner.actor, claim.owner.harness, claim.owner.session, claim.stage
        ),
        None if active_thread_delegates > 0 => format!(
            "unclaimed (advisory: {active_thread_delegates} active thread {} running; may still be writing)",
            if active_thread_delegates == 1 {
                "delegate"
            } else {
                "delegates"
            }
        ),
        None => "unclaimed".to_string(),
    };
    println!(
        "Where: branch {}; head {} ({drift}); worktree {} ({wt_clean}); claim {claim}",
        state.branch, head, wt_path
    );
    if let Some(brief) = state.latest_brief() {
        if let Some(base_revision) = &brief.base_revision {
            if let Some(drift) = report
                .brief
                .as_ref()
                .and_then(|brief| brief.base_drift.as_ref())
                .and_then(BriefBaseDrift::annotation)
            {
                let drift = drift.strip_prefix(" \u{2014} ").unwrap_or(&drift);
                println!("Brief: base `{base_revision}`: {drift}");
            }
        }
    }

    let mut blockers = Vec::new();
    if report.gates.is_empty() {
        if !state.is_closed() {
            blockers.push("gates: none recorded".to_string());
        }
    } else {
        let green = report.gates.iter().filter(|g| g.green_at_head).count();
        let total = report.gates.len();
        if green < total {
            let failing: Vec<&str> = report
                .gates
                .iter()
                .filter(|g| !g.green_at_head)
                .map(|g| g.name.as_str())
                .collect();
            blockers.push(format!(
                "gates: {green}/{total} green (failing: {})",
                failing.join(", ")
            ));
        }
    }
    if report.verdict_contested {
        blockers.push("review: contested verdicts".to_string());
    } else if !state.is_closed() && !report.has_valid_approval && !report.approval_waived_by_debt {
        let verdict = report
            .verdict
            .as_ref()
            .map_or("unreviewed", |v| match v.verdict {
                crate::model::Verdict::Approved => "approved",
                crate::model::Verdict::ChangesRequested => "changes-requested",
                crate::model::Verdict::CommentOnly => "comment-only",
            });
        if let Some(reason) = &report.approval_rejection_reason {
            blockers.push(format!(
                "review: {verdict} ({})",
                crate::render::one_line(reason)
            ));
        } else {
            blockers.push(format!("review: {verdict}"));
        }
    }
    if !report.open_blocking_findings.is_empty() {
        blockers.push(format!(
            "blocking findings: {}",
            report.open_blocking_findings.len()
        ));
    }
    if report.debt_outstanding {
        blockers.push("debt: owed".to_string());
    } else if matches!(
        report.debt_standing,
        Some(crate::state::DebtStanding::Declared)
    ) {
        blockers.push("debt: declared".to_string());
    }
    if !report.holds.is_empty() {
        blockers.push(format!("holds: {}", report.holds.len()));
    }
    let waiting_deps: Vec<String> = report
        .blocker_status
        .blockers_ready
        .iter()
        .filter(|b| !b.integrated)
        .map(|b| format!("{} ({})", b.change_id, b.status))
        .collect();
    if !waiting_deps.is_empty() {
        blockers.push(format!("blocked by: {}", waiting_deps.join(", ")));
    }
    if let Some(lw) = &report.lands_with {
        if !lw.open_members.is_empty() {
            blockers.push(format!("lands with: {}", lw.open_members.join(", ")));
        }
        if !lw.wedged_members.is_empty() {
            blockers.push(format!(
                "wedged lands-with: {}",
                lw.wedged_members.join(", ")
            ));
        }
        if !lw.open_cross_repo.is_empty() {
            blockers.push(format!(
                "lands with (cross-repo): {}",
                lw.open_cross_repo.join(", ")
            ));
        }
        if !lw.wedged_cross_repo.is_empty() {
            blockers.push(format!(
                "wedged lands-with (cross-repo): {}",
                lw.wedged_cross_repo.join(", ")
            ));
        }
    }
    if !report.unproved_items.is_empty() {
        blockers.push(format!("unproved items: {}", report.unproved_items.len()));
    }
    if report.proof_check_error.is_some() {
        blockers.push("proof check error".to_string());
    }
    if blockers.is_empty() {
        println!("Blockers: none");
    } else {
        println!("Blockers: {}", blockers.join("; "));
    }

    let next_step = crate::render::next_step(report);
    if active_thread_delegates > 0 && next_step.contains("snapshot") {
        println!(
            "Next step: {next_step} (advisory: active thread delegates are running and may still be writing to this worktree)"
        );
    } else {
        println!("Next step: {next_step}");
    }
    if !report.kept.is_empty() {
        println!("Kept context:");
        for kept in &report.kept {
            println!(
                "  - [{}] {}{}{}",
                kept.kind.as_str(),
                crate::render::one_line(&kept.body),
                kept.evidence
                    .as_deref()
                    .map(|evidence| format!(" (evidence: {})", crate::render::one_line(evidence)))
                    .unwrap_or_default(),
                crate::render::kept_citations(&kept.cites)
            );
        }
    }
    if journal.advisory_handoff.is_some()
        || !journal.lanes.is_empty()
        || !journal.open_items.is_empty()
        || !journal.from_fork_items.is_empty()
    {
        journal.render_markdown();
        if journal.advisory_handoff.is_some() {
            println!("\nRead the advisory handoff before acting on the next step.");
        }
    }
    Ok(())
}

pub fn prompt(ctx: &Ctx, reference: Option<&str>) -> Result<()> {
    let store = match reference {
        Some(_) => ctx.store()?,
        None => match ctx.store() {
            Ok(store) => store,
            Err(error) if not_inside_git_repository(&error) => return Ok(()),
            Err(error) => return Err(error),
        },
    };
    let change_id = match reference {
        Some(reference) => store.resolve_change(reference)?,
        None => match infer_change(&store, &ctx.cwd)? {
            Some(change_id) => change_id,
            None => return Ok(()),
        },
    };
    let (_, state) = ctx.load_state(&store, &change_id)?;
    if reference.is_none() && !cwd_is_in_recorded_worktree(&state, &ctx.cwd) {
        return Ok(());
    }
    let report = ctx.report(&store, &state)?;
    let patchset = state.latest_patchset().map_or("ps-00", |p| p.id.as_str());
    let stage = report
        .claim
        .as_ref()
        .map_or("-", |claim| claim.stage.as_str());
    let verdict = report
        .verdict
        .as_ref()
        .map_or("unreviewed", |verdict| match verdict.verdict {
            crate::model::Verdict::Approved => "approved",
            crate::model::Verdict::ChangesRequested => "changes-requested",
            crate::model::Verdict::CommentOnly => "comment-only",
        });
    let gates = if report.gates.is_empty() {
        "none"
    } else if report.gates.iter().all(|gate| gate.green_at_head) {
        "green"
    } else {
        "red"
    };
    println!(
        "{} {} {} {} gates:{}{}",
        state.slug,
        patchset,
        stage,
        verdict,
        gates,
        if state.holds.is_empty() {
            ""
        } else {
            " [hold]"
        }
    );
    Ok(())
}

pub(crate) fn not_inside_git_repository(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.to_string() == "not inside a Git repository (and no path override is set)"
    })
}

fn cwd_is_in_recorded_worktree(state: &ChangeState, cwd: &Path) -> bool {
    let cwd = canonical_or_owned(cwd);
    state
        .worktree
        .as_deref()
        .map(PathBuf::from)
        .map(|path| canonical_or_owned(&path))
        .is_some_and(|worktree| cwd.starts_with(worktree))
}

/// Branches and worktrees no open change and no active fork own. This is
/// where work disappears: nothing in the ledger or the journal names such a
/// ref, so every queue reports empty while it holds commits or edits.
///
/// The scan reads refs, `git worktree list`, and each candidate's index stat
/// data only. No tree is walked and no file content is read, because this
/// runs on every catchup and a check that reads trees is a check somebody
/// turns off.
/// Branches work integrates into: every open change's target, and a closed
/// change's unless that target is itself a change's work branch.
fn integration_branches(states: &BTreeMap<String, ChangeState>) -> BTreeSet<String> {
    let work_branches: BTreeSet<&str> =
        states.values().map(|state| state.branch.as_str()).collect();
    states
        .values()
        .filter(|state| !state.is_closed() || !work_branches.contains(state.target_branch.as_str()))
        .map(|state| state.target_branch.clone())
        .collect()
}

pub(crate) fn unowned_surface_with_limit(
    ctx: &Ctx,
    states: &BTreeMap<String, ChangeState>,
    forks: &[crate::commands::fork::ForkEntry],
    probe_limit: Option<usize>,
) -> Result<crate::inbox::Unowned> {
    unowned_surface_in(&ctx.cwd, states, forks, probe_limit)
}

fn unowned_surface_in(
    cwd: &Path,
    states: &BTreeMap<String, ChangeState>,
    forks: &[crate::commands::fork::ForkEntry],
    probe_limit: Option<usize>,
) -> Result<crate::inbox::Unowned> {
    let Ok(Some(target)) = gitio::primary_worktree_branch(cwd) else {
        return Ok(crate::inbox::Unowned::default());
    };

    let mut owned_branches: BTreeSet<String> = BTreeSet::new();
    let mut owned_worktrees: BTreeSet<PathBuf> = BTreeSet::new();
    for state in states.values().filter(|state| !state.is_closed()) {
        owned_branches.insert(state.branch.clone());
        if let Some(worktree) = state.worktree.as_deref() {
            owned_worktrees.insert(canonical_or_owned(Path::new(worktree)));
        }
    }
    for fork in forks.iter().filter(|fork| fork.retired.is_none()) {
        owned_branches.insert(fork.branch.clone());
        if let Some(worktree) = fork.worktree.as_deref() {
            owned_worktrees.insert(canonical_or_owned(Path::new(worktree)));
        }
    }
    owned_branches.insert(target.clone());
    owned_branches.extend(integration_branches(states));
    owned_branches.extend(gitio::default_branch_with_states(cwd, states));

    let now = chrono::Utc::now();
    let mut unowned = crate::inbox::Unowned::default();
    let inventory = gitio::worktree_inventory(cwd);
    for tip in gitio::branch_tips_with_divergences(cwd, &target).unwrap_or_default() {
        if owned_branches.contains(&tip.name) {
            continue;
        }
        let worktree = inventory
            .as_ref()
            .ok()
            .and_then(|inventory| {
                inventory.iter().find(|entry| {
                    !entry.prunable
                        && entry.path.exists()
                        && entry.branch.as_deref() == Some(tip.name.as_str())
                })
            })
            .map(|entry| entry.path.display().to_string());
        // A branch holds nothing the target lacks exactly when it is the
        // target's ancestor, so one count answers both.
        let counted = tip
            .divergence
            .or_else(|| gitio::divergence(cwd, &target, &tip.name).ok());
        let merged = match counted {
            Some((_, ahead)) => ahead == 0,
            None => gitio::is_ancestor(cwd, &tip.name, &target).unwrap_or(false),
        };
        let (behind, ahead) = counted
            .map(|(behind, ahead)| (Some(behind), Some(ahead)))
            .unwrap_or((None, None));
        let age_days = tip
            .committed_at
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|committed| (now - committed).num_days().max(0) as u64);
        let action = if merged {
            format!("git branch -d {}", tip.name)
        } else if worktree.is_some() {
            format!("arc begin <slug> --adopt {}", tip.name)
        } else {
            format!("arc fork adopt <slug> --branch {}", tip.name)
        };
        let row = crate::inbox::UnownedBranch {
            name: tip.name,
            age_days,
            ahead,
            behind,
            worktree,
            action,
        };
        if merged {
            unowned.merged_branches.push(row);
        } else {
            unowned.branches.push(row);
        }
    }

    let primary = gitio::primary_worktree(cwd).ok();
    let mut candidates: Vec<(String, gitio::WorktreeEntry)> = inventory
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            !entry.prunable
                && primary.as_deref() != Some(entry.path.as_path())
                && !owned_worktrees.contains(&canonical_or_owned(&entry.path))
        })
        .map(|entry| (entry.path.display().to_string(), entry))
        .collect();
    // Sort by path before probing dirtiness so prefix limits probe the exact
    // worktrees shown in bounded text output.
    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    let probe_count = match probe_limit {
        Some(limit) => limit.min(candidates.len()),
        None => candidates.len(),
    };
    let dirt_results = probe_worktree_dirt(&candidates[..probe_count]);

    for (index, (path, entry)) in candidates.into_iter().enumerate() {
        let (dirty_files, untracked_files) = dirt_results
            .get(index)
            .copied()
            .flatten()
            .map_or((None, None), |(dirty, untracked)| {
                (Some(dirty), Some(untracked))
            });
        let action = match &entry.branch {
            Some(branch) => format!("arc begin <slug> --adopt {branch}"),
            None => format!("git worktree remove {path}"),
        };
        unowned.worktrees.push(crate::inbox::UnownedWorktree {
            path,
            branch: entry.branch,
            dirty_files,
            untracked_files,
            action,
        });
    }
    unowned.branches.sort_by(|a, b| a.name.cmp(&b.name));
    unowned.merged_branches.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(unowned)
}

fn probe_worktree_dirt(
    candidates: &[(String, gitio::WorktreeEntry)],
) -> Vec<Option<(usize, usize)>> {
    if candidates.is_empty() {
        return Vec::new();
    }
    if candidates.len() == 1 {
        return vec![gitio::worktree_dirt(&candidates[0].1.path).ok()];
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(vec![None; candidates.len()]);
    let workers = 4.min(candidates.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((_, entry)) = candidates.get(idx) else {
                    break;
                };
                let probed = gitio::worktree_dirt(&entry.path).ok();
                results
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)[idx] = probed;
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Debug, Serialize)]
pub(crate) struct BuildRevision {
    pub commit: &'static str,
    pub dirty: &'static str,
}

impl BuildRevision {
    pub fn label(&self) -> String {
        if self.commit == "unknown" {
            "unknown".to_owned()
        } else {
            format!("{} ({})", self.commit, self.dirty)
        }
    }
}

pub(crate) fn build_revision() -> BuildRevision {
    BuildRevision {
        commit: env!("ARC_BUILD_COMMIT"),
        dirty: env!("ARC_BUILD_DIRTY"),
    }
}

fn build_comparison(commit: &str, head: &str, ancestor: bool) -> Option<&'static str> {
    if commit == "unknown" || head == "unknown" || commit == head {
        None
    } else if ancestor {
        Some("older")
    } else {
        Some("differs")
    }
}

pub(crate) fn build_warning(cwd: &Path) -> Option<String> {
    let root = gitio::toplevel(cwd).ok()?;
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).ok()?;
    let manifest: toml::Value = toml::from_str(&manifest).ok()?;
    if manifest.get("package")?.get("name")?.as_str()? != "arc-ledger" {
        return None;
    }
    let build = build_revision();
    let head = gitio::head(&root).ok()?;
    let ancestor = build.commit != "unknown"
        && build.commit != head
        && gitio::is_ancestor(&root, build.commit, &head).unwrap_or(false);
    let relation = match build_comparison(build.commit, &head, ancestor)? {
        "older" => "is older than",
        _ => "differs from",
    };
    let dirty = if build.dirty == "dirty" {
        " (dirty)"
    } else {
        ""
    };
    Some(format!(
        "warning: arc build {}{dirty} {relation} checkout {head}; reinstall arc",
        build.commit
    ))
}

pub(crate) fn render_build_warning(cwd: &Path) {
    if let Some(warning) = build_warning(cwd) {
        println!("{warning}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `/proc` answers for one process.
    struct Process {
        pid: u32,
        parent: Result<Option<u32>, String>,
        environ: Result<Vec<u8>, String>,
    }

    /// A process chain as a table.
    struct Chain(Vec<Process>);

    impl Chain {
        fn depth(&self, entry: (&str, &str), start: u32) -> Result<usize, String> {
            let find = |pid: u32| {
                self.0
                    .iter()
                    .find(|process| process.pid == pid)
                    .expect("known pid")
            };
            export_depth_in(
                entry.0,
                entry.1,
                start,
                |pid| find(pid).parent.clone(),
                |pid| find(pid).environ.clone(),
            )
        }
    }

    fn process(
        pid: u32,
        parent: Result<Option<u32>, String>,
        environ: Result<Vec<u8>, String>,
    ) -> Process {
        Process {
            pid,
            parent,
            environ,
        }
    }

    fn environ(entries: &[&str]) -> Result<Vec<u8>, String> {
        Ok(entries.join("\0").into_bytes())
    }

    #[test]
    fn export_depth_is_the_distance_to_the_nearest_exporter() {
        let chain = Chain(vec![
            process(30, Ok(Some(20)), environ(&["X=1"])),
            process(20, Ok(Some(10)), environ(&["V=s", "X=1"])),
            process(10, Ok(None), environ(&["X=1"])),
        ]);
        assert_eq!(chain.depth(("V", "s"), 30), Ok(2));
    }

    #[test]
    fn export_depth_names_why_the_chain_cannot_be_read() {
        let denied = "cannot read the environment of process 20: Permission denied (os error 13)";
        let chain = Chain(vec![
            process(30, Ok(Some(20)), environ(&[])),
            process(20, Ok(Some(10)), Err(denied.to_string())),
        ]);
        assert_eq!(chain.depth(("V", "s"), 30), Err(denied.to_string()));

        let gone = "cannot read /proc/30/status: No such file or directory (os error 2)";
        let chain = Chain(vec![process(30, Err(gone.to_string()), environ(&[]))]);
        assert_eq!(chain.depth(("V", "s"), 30), Err(gone.to_string()));
    }

    #[test]
    fn export_depth_says_when_no_ancestor_is_shown_to_have_exported() {
        let chain = Chain(vec![
            process(30, Ok(Some(20)), environ(&[])),
            process(20, Ok(Some(10)), environ(&["V=s"])),
            process(10, Ok(None), environ(&["V=s"])),
        ]);
        assert_eq!(
            chain.depth(("V", "s"), 30),
            Err(
                "the process chain ends at process 10 with every ancestor still carrying V"
                    .to_string()
            )
        );
    }

    fn claim(harness: &'static str, variable: &'static str) -> SessionClaim {
        SessionClaim {
            harness,
            variable,
            session: format!("{harness}-session"),
        }
    }

    #[test]
    fn the_nearest_exporter_owns_the_process() {
        let claims = [
            claim("claude", "CLAUDE_CODE_SESSION_ID"),
            claim("pi", "PI_SESSION_ID"),
        ];
        let owner = owner_by_ancestry(&claims, &[Ok(3), Ok(1)]).unwrap();
        assert_eq!(owner.harness, "pi");
    }

    #[test]
    fn a_tie_the_ancestry_read_cleanly_has_no_reason_to_give() {
        let claims = [
            claim("claude", "CLAUDE_CODE_SESSION_ID"),
            claim("pi", "PI_SESSION_ID"),
        ];
        assert_eq!(
            owner_by_ancestry(&claims, &[Ok(1), Ok(1)]).err(),
            Some(Vec::new())
        );
    }

    #[test]
    fn an_unreadable_origin_leaves_ownership_undecided_and_names_its_cause() {
        let claims = [
            claim("claude", "CLAUDE_CODE_SESSION_ID"),
            claim("pi", "PI_SESSION_ID"),
        ];
        let origins = [Err("cannot read process 1".to_string()), Ok(1)];
        assert_eq!(
            owner_by_ancestry(&claims, &origins).err(),
            Some(vec![
                "CLAUDE_CODE_SESSION_ID: cannot read process 1".to_string()
            ])
        );
    }

    #[test]
    fn the_ambiguity_report_names_what_the_ancestry_could_not_read() {
        let claims = vec![
            claim("claude", "CLAUDE_CODE_SESSION_ID"),
            claim("pi", "PI_SESSION_ID"),
        ];
        let tie = Ambiguity {
            claims,
            unread: Vec::new(),
        };
        assert_eq!(
            ambiguity_line(&tie),
            "CLAUDE_CODE_SESSION_ID (claude) and PI_SESSION_ID (pi); set ARC_HARNESS and ARC_SESSION by hand"
        );
        let unread = Ambiguity {
            claims: tie.claims,
            unread: vec![
                "CLAUDE_CODE_SESSION_ID: cannot read process 1".to_string(),
                "PI_SESSION_ID: cannot read process 1".to_string(),
            ],
        };
        assert_eq!(
            ambiguity_line(&unread),
            "CLAUDE_CODE_SESSION_ID (claude) and PI_SESSION_ID (pi); the process ancestry cannot decide it (CLAUDE_CODE_SESSION_ID: cannot read process 1; PI_SESSION_ID: cannot read process 1); set ARC_HARNESS and ARC_SESSION by hand"
        );
    }

    #[test]
    fn build_revision_comparison() {
        assert_eq!(build_comparison("a", "b", true), Some("older"));
        assert_eq!(build_comparison("a", "b", false), Some("differs"));
        assert_eq!(build_comparison("a", "a", true), None);
        assert_eq!(build_comparison("unknown", "b", false), None);
        assert_eq!(build_comparison("a", "unknown", false), None);
    }

    #[test]
    fn unowned_surface_sorts_before_probing_and_honors_probe_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        for args in [
            vec!["init", "-b", "master"],
            vec!["config", "user.name", "Tester"],
            vec!["config", "user.email", "tester@example.invalid"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            gitio::git(&root, &args).unwrap();
        }
        std::fs::write(root.join("tracked.txt"), "base\n").unwrap();
        gitio::git(&root, &["add", "."]).unwrap();
        gitio::git(&root, &["commit", "-m", "initial"]).unwrap();

        // Create worktrees in reverse lexical order so sorting before probing is exercised.
        for name in ["wt-c", "wt-a", "wt-b"] {
            let wt = tmp.path().join(name);
            gitio::git(
                &root,
                &["worktree", "add", "-b", name, wt.to_str().unwrap()],
            )
            .unwrap();
            std::fs::write(wt.join("tracked.txt"), format!("{name} dirty\n")).unwrap();
            std::fs::write(wt.join("untracked.txt"), "extra\n").unwrap();
        }

        let limited = unowned_surface_in(&root, &BTreeMap::new(), &[], Some(1)).unwrap();
        assert_eq!(limited.worktrees.len(), 3);
        assert!(limited.worktrees[0].path.ends_with("wt-a"));
        assert!(limited.worktrees[1].path.ends_with("wt-b"));
        assert!(limited.worktrees[2].path.ends_with("wt-c"));
        assert_eq!(limited.worktrees[0].dirty_files, Some(1));
        assert_eq!(limited.worktrees[0].untracked_files, Some(1));
        assert_eq!(limited.worktrees[1].dirty_files, None);
        assert_eq!(limited.worktrees[1].untracked_files, None);
        assert_eq!(limited.worktrees[2].dirty_files, None);
        assert_eq!(limited.worktrees[2].untracked_files, None);

        let full = unowned_surface_in(&root, &BTreeMap::new(), &[], None).unwrap();
        assert_eq!(full.worktrees.len(), 3);
        for row in &full.worktrees {
            assert_eq!(row.dirty_files, Some(1), "row: {row:?}");
            assert_eq!(row.untracked_files, Some(1), "row: {row:?}");
        }
    }
}
