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
    let open = open_changes(store)?;
    if let Some(branch) = gitio::current_branch(cwd)? {
        let matches = open
            .iter()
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

#[derive(Serialize)]
struct PlanningSeries {
    file: String,
    title: String,
    open: usize,
    total: usize,
}

#[derive(Serialize)]
struct PlanningWorkbench {
    name: String,
    purpose: String,
    facts: String,
    stale: bool,
}

#[derive(Serialize)]
struct PlanningOpenItem {
    file: String,
    kind: String,
    topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    heading: Option<String>,
    tier: &'static str,
}

#[derive(Serialize)]
struct PlanningQuestion {
    file: String,
    question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    heading: Option<String>,
    settle_by: String,
    asked_at: String,
}

#[derive(Serialize)]
struct PlanningChange {
    change_id: String,
    title: String,
    branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<String>,
    stage: &'static str,
    has_patchset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    series: Option<String>,
}

#[derive(Serialize)]
struct PlanningSession {
    harness: String,
    session: String,
    last_activity: String,
    artifacts: usize,
    workbenches: usize,
}

#[derive(Serialize)]
struct PlanningResumeOutput {
    schema: &'static str,
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_dir: Option<String>,
    active_series: Vec<PlanningSeries>,
    open_workbenches: Vec<PlanningWorkbench>,
    open_items: Vec<PlanningOpenItem>,
    open_questions: Vec<PlanningQuestion>,
    lanes: Vec<journal::LaneEntry>,
    open_changes: Vec<PlanningChange>,
    recent_sessions: Vec<PlanningSession>,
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
    let claim = match &report.claim {
        Some(claim) => format!(
            "{} via {}/{} ({})",
            claim.owner.actor, claim.owner.harness, claim.owner.session, claim.stage
        ),
        None => "unclaimed".to_string(),
    };
    println!(
        "Where: branch {}; head {} ({drift}); worktree {} ({wt_clean}); claim {claim}",
        state.branch, head, wt_path
    );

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

    println!("Next step: {}", crate::render::next_step(report));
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

pub fn resume(
    ctx: &Ctx,
    reference: Option<&str>,
    json: bool,
    get: Option<&str>,
    fields: Option<&str>,
) -> Result<()> {
    if let Some(reference) = reference {
        let store = ctx.store()?;
        let change_id = store.resolve_change(reference)?;
        return resume_change(ctx, &store, &change_id, json, get, fields);
    }

    match Store::discover_existing_for_reading(&ctx.cwd) {
        Ok(Some(store)) => {
            if let Some(change_id) = infer_change(&store, &ctx.cwd)? {
                let store = ctx.store()?;
                return resume_change(ctx, &store, &change_id, json, get, fields);
            }
            resume_planning(ctx, Some(&store), json, get, fields)
        }
        Ok(None) => resume_planning(ctx, None, json, get, fields),
        Err(error) if not_inside_git_repository(&error) => {
            if journal::resolve_dir(&ctx.cwd).is_ok() {
                resume_planning(ctx, None, json, get, fields)
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    }
}

fn resume_change(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    json: bool,
    get: Option<&str>,
    fields: Option<&str>,
) -> Result<()> {
    let (_, state) = ctx.load_state(store, change_id)?;
    let status = commands::status_output(ctx, store, &state)?;
    let journal =
        journal::context_for_change(ctx, store, &state, status.report.current_head.as_deref())?;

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

    println!("# {} (`{}`)", state.title, state.change_id);
    if let Some(brief) = state.latest_brief() {
        println!("\n## Brief (v{})\n", state.briefs.len());
        if let Some(base_revision) = &brief.base_revision {
            let drift = status
                .report
                .brief
                .as_ref()
                .and_then(|brief| brief.base_drift.as_ref())
                .and_then(BriefBaseDrift::annotation)
                .unwrap_or_default();
            println!("- Base revision: `{base_revision}`{drift}\n");
        }
        if !brief.acceptance_probes.is_empty() {
            println!("- Acceptance probes:");
            for probe in &brief.acceptance_probes {
                println!(
                    "  - `{}`: `{}`{}",
                    probe.name,
                    probe.command,
                    probe.display_suffix()
                );
            }
            println!();
        }
        print!("{}", brief.body);
        if !brief.body.ends_with('\n') {
            println!();
        }
    }
    println!("\n## Claim / Stage\n");
    match &status.report.claim {
        Some(claim) => println!(
            "- {} via {}/{}: `{}`{}",
            claim.owner.actor,
            claim.owner.harness,
            claim.owner.session,
            claim.stage,
            claim
                .note
                .as_deref()
                .map(|note| format!(" — {note}"))
                .unwrap_or_default()
        ),
        None => println!("- (unclaimed)"),
    }
    println!("\n## Worktree\n");
    println!(
        "- Branch head: {}",
        match (
            status.report.latest_patchset.as_ref(),
            status.report.head_matches_latest_patchset,
        ) {
            (None, _) => "no patchset recorded",
            (Some(_), true) => "matches the newest patchset",
            (Some(_), false) => "has moved past the newest patchset",
        }
    );
    println!(
        "- Uncommitted edits: {}",
        match status.report.worktree_dirty {
            Some(true) => "present",
            Some(false) => "absent",
            None => "unknown",
        }
    );
    if let Some(fork) = &status.report.from_fork {
        println!("\n## From Fork\n");
        println!("- Fork: {} (`{}`)", fork.slug, fork.branch);
        println!("- Source base: `{}`", fork.base);
        println!("- Source head: `{}`", fork.head);
        println!("- Source tree: `{}`", fork.tree);
        println!(
            "- The link records where the work came from. It is not review coverage: \
             this change's own patchset, gates, and verdict are what integration reads."
        );
    }
    for correction in &status.report.operator_corrections {
        println!("\n## Operator correction\n\n{}", correction.summary());
    }
    if let Some(guards) = &status.report.review_guards {
        let summary = guards.summary();
        if !summary.is_empty() {
            println!("\n## Review guards\n\n{summary}");
        }
    }

    // Before findings: a rejected approach is worth more to a cold session
    // than an open defect, because nothing else will stop it being re-tried.
    println!("\n## Kept Context\n");
    if status.report.kept.is_empty() {
        println!("- (none kept)");
    } else {
        for kept in &status.report.kept {
            // Flattened: a stored newline must not break the bullet list or
            // inject a heading into the section that follows.
            println!(
                "- **{}** — {}{}{}",
                kept.kind.as_str(),
                crate::render::one_line(&kept.body),
                kept.evidence
                    .as_deref()
                    .map(|evidence| format!(" _(evidence: {})_", crate::render::one_line(evidence)))
                    .unwrap_or_default(),
                crate::render::kept_citations(&kept.cites)
            );
        }
    }
    println!("\n## Open Findings\n");
    let findings = status
        .report
        .findings
        .iter()
        .filter(|finding| {
            !matches!(
                finding.status.as_str(),
                "resolved" | "acceptedrisk" | "obsolete"
            )
        })
        .collect::<Vec<_>>();
    if findings.is_empty() {
        println!("- (none)");
    } else {
        for finding in findings {
            let reason = finding
                .resolution_commit_status
                .as_ref()
                .filter(|status| status.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            println!(
                "- `{}` [{}] {}{reason}",
                finding.id, finding.status, finding.summary
            );
        }
    }
    println!("\n## Gates at Head\n");
    if status.report.gates.is_empty() {
        println!("- (none)");
    } else {
        for gate in &status.report.gates {
            println!("- {}: {}", gate.name, crate::render::gate_line(gate));
        }
    }
    if journal.advisory_handoff.is_some() {
        journal.render_markdown();
        println!("\nRead the advisory handoff before acting on the next step.");
    }
    println!("\nNext step: {}", crate::render::next_step(&status.report));
    if journal.advisory_handoff.is_none() {
        journal.render_markdown();
    }
    Ok(())
}

fn resume_planning(
    ctx: &Ctx,
    store: Option<&Store>,
    json: bool,
    get: Option<&str>,
    fields: Option<&str>,
) -> Result<()> {
    let states = match store {
        Some(store) => store.readable_states()?,
        None => BTreeMap::new(),
    };
    let journal_dir = journal::resolve_dir(&ctx.cwd).ok();
    let events = journal_dir
        .as_deref()
        .and_then(|dir| journal::local_events(dir).ok().flatten())
        .unwrap_or_default();

    let mut change_series: BTreeMap<String, String> = BTreeMap::new();
    let mut active_series: Vec<PlanningSeries> = journal::series::active_in(&events)
        .into_iter()
        .map(|plan| {
            let mut total = 0usize;
            let mut open = 0usize;
            for item in plan.items.iter().filter(|item| item.stands()) {
                total += 1;
                let complete =
                    if let Some(id) = item.change.as_deref().filter(|_| item.project.is_none()) {
                        change_series
                            .entry(id.to_owned())
                            .or_insert_with(|| plan.file.clone());
                        states
                            .get(id)
                            .and_then(|s| s.closure.as_ref())
                            .is_some_and(|c| c.outcome == crate::model::Closure::Integrated)
                    } else {
                        item.change.is_none() && item.state == journal::series::ItemState::Done
                    };
                if !complete {
                    open += 1;
                }
            }
            PlanningSeries {
                file: plan.file,
                title: plan.title,
                open,
                total,
            }
        })
        .collect();
    active_series.sort_by(|a, b| {
        (a.open == 0)
            .cmp(&(b.open == 0))
            .then_with(|| b.file.cmp(&a.file))
    });

    let mut open_workbenches = Vec::new();
    let mut open_items = Vec::new();
    let mut open_questions = Vec::new();
    if journal_dir.is_some() {
        if let Ok(collected) = journal::collect_open(ctx, None, true) {
            open_workbenches = collected
                .workbenches
                .iter()
                .map(|wb| PlanningWorkbench {
                    name: wb.name().to_owned(),
                    purpose: wb.purpose().to_owned(),
                    facts: wb.facts(),
                    stale: wb.is_stale(),
                })
                .collect();
            let tiers = journal::TierSelection::of(&collected, None);
            for (tier, entries) in [
                ("primary", tiers.open),
                ("later", tiers.later),
                ("feature-request", tiers.feature_requests),
                ("feedback", tiers.feedback),
            ] {
                for entry in entries {
                    open_items.push(PlanningOpenItem {
                        file: entry.file.clone(),
                        kind: entry.kind.clone().unwrap_or_default(),
                        topic: entry.topic.clone(),
                        heading: entry.heading.clone(),
                        tier,
                    });
                }
            }
            open_questions = collected
                .questions
                .into_iter()
                .filter(|q| q.disposition == journal::QuestionDisposition::Open)
                .map(|q| PlanningQuestion {
                    file: q.question.file,
                    question: q.question.question,
                    heading: q.question.heading,
                    settle_by: q.question.settle_by.unwrap_or_else(|| "person".to_owned()),
                    asked_at: q.question.asked_at,
                })
                .collect();
        }
    }

    let mut lanes = journal::lanes_from_journal(&events, chrono::Utc::now());
    lanes.sort_by(|a, b| {
        (a.state != "live")
            .cmp(&(b.state != "live"))
            .then_with(|| b.last_activity.cmp(&a.last_activity))
            .then_with(|| a.topic.cmp(&b.topic))
    });

    let mut open_change_states: Vec<&ChangeState> =
        states.values().filter(|state| !state.is_closed()).collect();
    open_change_states.sort_by(|a, b| {
        startup::latest_activity(b)
            .cmp(&startup::latest_activity(a))
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    let open_changes: Vec<PlanningChange> = open_change_states
        .into_iter()
        .map(|state| PlanningChange {
            change_id: state.change_id.clone(),
            title: state.title.clone(),
            branch: state.branch.clone(),
            worktree: state.worktree.clone(),
            stage: startup::choice_stage(state),
            has_patchset: state.latest_patchset().is_some(),
            series: change_series.get(&state.change_id).cloned(),
        })
        .collect();

    let recent_sessions = planning_recent_sessions(&events);

    let output = PlanningResumeOutput {
        schema: "arc-resume/8",
        mode: "planning",
        journal_dir: journal_dir.map(|dir| dir.display().to_string()),
        active_series,
        open_workbenches,
        open_items,
        open_questions,
        lanes,
        open_changes,
        recent_sessions,
    };

    if json || get.is_some() || fields.is_some() {
        commands::print_projected(serde_json::to_value(output)?, get, fields)?;
        return Ok(());
    }

    println!("# Planning Context");
    println!("\n- No open change matches `{}`.", ctx.cwd.display());
    if let Some(dir) = &output.journal_dir {
        println!("- Journal: `{dir}`");
    }

    let empty = output.open_changes.is_empty()
        && output.active_series.is_empty()
        && output.open_workbenches.is_empty()
        && output.open_items.is_empty()
        && output.open_questions.is_empty()
        && output.lanes.is_empty();
    if empty {
        println!("\n- No open changes, active series, workbenches, or open journal items found.");
    }

    if !output.open_changes.is_empty() {
        println!("\n## Open Changes\n");
        for change in &output.open_changes {
            let status = if !change.has_patchset {
                "no-patchset"
            } else {
                change.stage
            };
            let series = change
                .series
                .as_deref()
                .and_then(|file| journal::parse_artifact_name(file).map(|(_, topic, _)| topic))
                .map(|slug| format!(" (series {slug})"))
                .unwrap_or_default();
            let wt = change
                .worktree
                .as_deref()
                .map(|path| format!(" — `{path}`"))
                .unwrap_or_default();
            println!(
                "- `{}` [{status}]{series}: {}{wt}",
                change.change_id,
                crate::render::one_line(&change.title)
            );
        }
    }

    if !output.active_series.is_empty() {
        println!("\n## Active Series\n");
        for series in &output.active_series {
            println!(
                "- `{}` — {} ({}/{} open)",
                series.file,
                crate::render::one_line(&series.title),
                series.open,
                series.total
            );
        }
    }

    if !output.open_workbenches.is_empty() {
        println!("\n## Open Workbenches\n");
        for wb in &output.open_workbenches {
            let stale = if wb.stale { " [stale]" } else { "" };
            println!(
                "- `{}`{stale} — {} ({})",
                wb.name,
                crate::render::one_line(&wb.purpose),
                wb.facts
            );
        }
    }

    if !output.open_items.is_empty() {
        println!("\n## Open Journal Items\n");
        for item in &output.open_items {
            let label = item.heading.as_deref().unwrap_or(&item.topic);
            let tier = if item.tier == "primary" {
                String::new()
            } else {
                format!(" ({})", item.tier)
            };
            println!(
                "- `{}` [{}]{tier} — {}",
                item.file,
                item.kind,
                crate::render::one_line(label)
            );
        }
    }

    if !output.open_questions.is_empty() {
        println!("\n## Open Questions\n");
        for q in &output.open_questions {
            let text = q
                .heading
                .as_deref()
                .map(crate::render::one_line)
                .unwrap_or_else(|| "(no heading)".to_owned());
            println!(
                "- `{}` `{}` [settle: {}] — {text}",
                q.file, q.question, q.settle_by
            );
        }
    }

    if !output.lanes.is_empty() {
        println!("\n## Lanes\n");
        for lane in &output.lanes {
            let status = lane
                .status
                .as_deref()
                .map(|s| format!(" — {}", crate::render::one_line(s)))
                .unwrap_or_default();
            println!(
                "- `{}` [{}] ({}){status}",
                lane.topic, lane.state, lane.owner
            );
        }
    }

    if !output.recent_sessions.is_empty() {
        println!("\n## Recent Sessions\n");
        for session in &output.recent_sessions {
            println!(
                "- `{}` `{}` — last activity {} ({} artifacts, {} workbenches)",
                session.harness,
                session.session,
                session.last_activity,
                session.artifacts,
                session.workbenches
            );
        }
    }

    if !output.open_changes.is_empty() {
        println!(
            "\nNext step: `arc resume <CHANGE>` (or cd to a change worktree; `arc catchup` for the full queue)"
        );
    } else if !output.active_series.is_empty() {
        println!("\nNext step: `arc progress` (or `arc catchup`; `arc journal open`)");
    } else if !output.open_items.is_empty() || !output.open_workbenches.is_empty() {
        println!("\nNext step: `arc journal open` (or `arc catchup`)");
    } else {
        println!("\nNext step: `arc catchup` (or `arc guide orient`)");
    }
    Ok(())
}

fn planning_recent_sessions(events: &[journal::JournalEvent]) -> Vec<PlanningSession> {
    struct Acc<'a> {
        last_ts: Option<chrono::DateTime<chrono::Utc>>,
        last_idx: usize,
        artifacts: BTreeSet<&'a str>,
        workbenches: BTreeSet<String>,
    }
    let mut sessions: BTreeMap<(&str, &str), Acc<'_>> = BTreeMap::new();
    for (idx, event) in events.iter().enumerate() {
        if !event.known() {
            continue;
        }
        let (Some(harness), Some(session)) = (event.harness(), event.session()) else {
            continue;
        };
        let ts = event.timestamp();
        let acc = sessions.entry((harness, session)).or_insert_with(|| Acc {
            last_ts: ts,
            last_idx: idx,
            artifacts: BTreeSet::new(),
            workbenches: BTreeSet::new(),
        });
        acc.last_ts = acc.last_ts.max(ts);
        acc.last_idx = idx;
        if matches!(event.event.as_str(), "note" | "transition") {
            if let Some(file) = event.file.as_deref() {
                acc.artifacts.insert(file);
            }
        } else if matches!(
            event.event.as_str(),
            "workbench-opened" | "workbench-adopted" | "workbench-linked"
        ) {
            if let Ok(raw) = serde_json::to_value(event) {
                if let Some(wb) = raw.get("workbench").and_then(serde_json::Value::as_str) {
                    acc.workbenches.insert(wb.to_owned());
                }
            }
        }
    }
    let mut ordered: Vec<_> = sessions
        .into_iter()
        .filter_map(|((harness, session), acc)| {
            let ts = acc.last_ts?;
            Some((
                ts,
                acc.last_idx,
                harness,
                session,
                acc.artifacts.len(),
                acc.workbenches.len(),
            ))
        })
        .collect();
    ordered.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(b.2))
            .then_with(|| a.3.cmp(b.3))
    });
    ordered
        .into_iter()
        .take(5)
        .map(
            |(ts, _, harness, session, artifacts, workbenches)| PlanningSession {
                harness: harness.to_owned(),
                session: session.to_owned(),
                last_activity: ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                artifacts,
                workbenches,
            },
        )
        .collect()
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

fn not_inside_git_repository(error: &anyhow::Error) -> bool {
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

pub(crate) fn unowned_surface_with(
    ctx: &Ctx,
    states: &BTreeMap<String, ChangeState>,
    forks: &[crate::commands::fork::ForkEntry],
) -> Result<crate::inbox::Unowned> {
    let Ok(Some(target)) = gitio::primary_worktree_branch(&ctx.cwd) else {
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
    owned_branches.extend(gitio::default_branch_with_states(&ctx.cwd, states));

    let now = chrono::Utc::now();
    let mut unowned = crate::inbox::Unowned::default();
    let inventory = gitio::worktree_inventory(&ctx.cwd);
    for tip in gitio::branch_tips_with_divergences(&ctx.cwd, &target).unwrap_or_default() {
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
            .or_else(|| gitio::divergence(&ctx.cwd, &target, &tip.name).ok());
        let merged = match counted {
            Some((_, ahead)) => ahead == 0,
            None => gitio::is_ancestor(&ctx.cwd, &tip.name, &target).unwrap_or(false),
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

    let primary = gitio::primary_worktree(&ctx.cwd).ok();
    for entry in inventory.unwrap_or_default() {
        if entry.prunable || primary.as_deref() == Some(entry.path.as_path()) {
            continue;
        }
        if owned_worktrees.contains(&canonical_or_owned(&entry.path)) {
            continue;
        }
        let (dirty_files, untracked_files) = match gitio::worktree_dirt(&entry.path) {
            Ok((dirty, untracked)) => (Some(dirty), Some(untracked)),
            Err(_) => (None, None),
        };
        let action = match &entry.branch {
            Some(branch) => format!("arc begin <slug> --adopt {branch}"),
            None => format!("git worktree remove {}", entry.path.display()),
        };
        unowned.worktrees.push(crate::inbox::UnownedWorktree {
            path: entry.path.display().to_string(),
            branch: entry.branch,
            dirty_files,
            untracked_files,
            action,
        });
    }
    unowned.branches.sort_by(|a, b| a.name.cmp(&b.name));
    unowned.merged_branches.sort_by(|a, b| a.name.cmp(&b.name));
    unowned.worktrees.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(unowned)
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
}
