//! Positive identification of a native child a binding names: a session one
//! harness session spawned inside its own harness, such as a Claude subagent
//! or a Codex `thread_spawn` thread.
//!
//! A Claude subagent has no session of its own. Its recording sits under its
//! parent's, and tapes names it `<parent>::<agent>`. Any other harness's child
//! is an ordinary session whose own recording names the parent. Either way the
//! pinned tapes reader must find exactly one recording that names both, or the
//! binding is refused with a fixed reason.

/// The session key a cost read measures a bound child under: `<parent>::<agent>`
/// for a Claude subagent, and the child's own session id elsewhere.
pub(crate) fn child_key(harness: &str, parent: &str, child: &str) -> String {
    if harness == "claude" {
        format!("{parent}::{child}")
    } else {
        child.to_string()
    }
}

fn backends(harness: &str) -> Vec<Box<dyn agent_tapes_core::backend::Backend>> {
    agent_tapes_core::backend::backends()
        .into_iter()
        .filter(|backend| backend.harness() == harness)
        .collect()
}

/// Identify `child` as `parent`'s native child in `harness`, or say why the
/// pinned reader cannot. Reasons are fixed and never echo a value.
pub(crate) fn identify(
    harness: &str,
    parent: &str,
    child: &str,
) -> std::result::Result<(), &'static str> {
    let backends = backends(harness);
    if backends.is_empty() {
        return Err("the pinned reader has no session store for this harness");
    }
    if harness == "claude" {
        claude_child(&backends, parent, child)
    } else {
        spawned_child(&backends, harness, parent, child)
    }
}

fn claude_child(
    backends: &[Box<dyn agent_tapes_core::backend::Backend>],
    parent: &str,
    child: &str,
) -> std::result::Result<(), &'static str> {
    let resolved = agent_tapes_core::resolve_session(backends, parent)
        .ok()
        .filter(|resolved| resolved.session.id == parent)
        .ok_or("the parent session does not resolve to exactly one recording")?;
    let lineage = agent_tapes_core::lineage_with_backends(
        backends,
        agent_tapes_core::Selection::IdInHarness {
            id: parent,
            harness: "claude",
        },
    )
    .map_err(|_| "the parent session's children cannot be read")?;
    let named: Vec<_> = lineage
        .lineage
        .children
        .iter()
        .filter(|relative| relative.reference == child)
        .collect();
    let relative = match named.as_slice() {
        [] => return Err("the parent session records no child with this agent id"),
        [one] => *one,
        _ => return Err("the parent session records this agent id more than once"),
    };
    if !relative.resolved {
        return Err("the child's recording is not in the store");
    }
    // The child's own records must name this parent and this agent alone.
    let backend = &backends[resolved.backend_index];
    backend
        .stream_child_transcript(&resolved.session, child, &mut |_| Ok(()))
        .map_err(|_| "the child's recording does not name this parent and agent")?;
    Ok(())
}

fn spawned_child(
    backends: &[Box<dyn agent_tapes_core::backend::Backend>],
    harness: &str,
    parent: &str,
    child: &str,
) -> std::result::Result<(), &'static str> {
    agent_tapes_core::resolve_session(backends, child)
        .ok()
        .filter(|resolved| resolved.session.id == child)
        .ok_or("the child session does not resolve to exactly one recording")?;
    let lineage = agent_tapes_core::lineage_with_backends(
        backends,
        agent_tapes_core::Selection::IdInHarness { id: child, harness },
    )
    .map_err(|_| "the child session's lineage cannot be read")?;
    match lineage.lineage.parent {
        Some(named) if named.native_id == parent => Ok(()),
        Some(_) => Err("the child's recording names another parent"),
        None => Err("the child's recording names no parent"),
    }
}
