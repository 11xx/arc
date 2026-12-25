use super::*;

pub fn update_ref(cwd: &Path, name: &str, value: &str) -> Result<()> {
    git(cwd, &["update-ref", name, value])?;
    Ok(())
}

/// One ref move: the value the ref is expected to hold, and the one it is to
/// hold instead.
pub struct RefUpdate {
    pub name: String,
    pub old: String,
    pub new: String,
}

/// Move every named ref in one Git transaction: either all of them land or
/// none of them does.
///
/// Each move states the value its ref is expected to hold, so a ref something
/// else moved in the meantime fails the whole transaction rather than being
/// overwritten. Moving refs one at a time instead leaves a repository whose
/// refs sit on two histories whenever anything interrupts the sequence, and
/// no reader can tell which of them is the one that was meant.
pub fn update_refs(cwd: &Path, updates: &[RefUpdate]) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut input = String::from("start\n");
    for RefUpdate { name, old, new } in updates {
        input.push_str(&format!("update {name} {new} {old}\n"));
    }
    // `prepare` takes the lock on every ref and `commit` releases it, so a
    // failure anywhere in between is a transaction Git rolls back itself.
    input.push_str("prepare\ncommit\n");
    git_piped(cwd, &["update-ref", "--stdin"], input.as_bytes())?;
    Ok(())
}

pub(super) fn ref_value_uncached(cwd: &Path, name: &str) -> Result<Option<String>> {
    let mut command = git_command_for(cwd);
    command
        .args(["rev-parse", "--verify", "--quiet", name])
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to read {name} in {}", cwd.display()))?;
    if !out.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}

/// What a ref holds, or nothing where the repository has no such ref. An
/// annotated tag answers with its tag object, which is what its ref holds.
pub fn ref_value(cwd: &Path, name: &str) -> Result<Option<String>> {
    if is_cwd_sensitive_spec(name.as_bytes()) {
        return ref_value_uncached(cwd, name);
    }
    let oid = is_object_id(name);
    answers::maybe_cached_text(cwd, &["ref_value", name], oid, || {
        if let Some(ObjectInfo::Found { id, .. }) = batch_info(cwd, name.as_bytes()) {
            return Ok((Some(id), true));
        }
        // Dangling refs and nonexistent full OIDs report `missing` from
        // `cat-file` while `rev-parse --verify --quiet` still resolves them.
        let found = ref_value_uncached(cwd, name)?;
        let cache = found.is_some() || !oid;
        Ok((found, cache))
    })
}

pub fn delete_ref(cwd: &Path, name: &str) -> Result<()> {
    git(cwd, &["update-ref", "-d", name])?;
    Ok(())
}

/// Where the pins that hold each patchset's head live.
pub const KEEP_PREFIX: &str = "refs/arc/keep/";

/// One retention ref per patchset: reviewed heads must stay reachable
/// individually, including across branch rewinds.
pub fn retention_ref(change_id: &str, patchset_id: &str) -> String {
    format!("{KEEP_PREFIX}{change_id}/{patchset_id}")
}

pub fn retention_prefix(change_id: &str) -> String {
    format!("{KEEP_PREFIX}{change_id}/")
}

/// The ref that keeps a recorded tree reachable. A tree named only in the
/// ledger is a string; Git does not read JSON, and a garbage collection would
/// take the evidence away while the claim to it remained.
pub fn tree_retention_ref(change_id: &str, event_id: &str) -> String {
    format!("refs/arc/tree/{change_id}/{event_id}")
}

pub fn tree_retention_prefix(change_id: &str) -> String {
    format!("refs/arc/tree/{change_id}/")
}

/// The ref that keeps a synthesized merge reachable while evidence cites it.
///
/// The commit is on no branch, so nothing else holds it; naming it by its own
/// id makes re-evaluating the same merge idempotent rather than accumulating a
/// ref per run.
pub fn merge_retention_ref(change_id: &str, commit: &str) -> String {
    format!("refs/arc/tree/{change_id}/merge-{commit}")
}

/// The ref that keeps a composed landing head reachable while the gate
/// evidence recorded at it is cited. A failed attempt's head is on no branch
/// and in no rewrite map; this pin is all that holds it, and it goes with the
/// change's other tree pins.
pub fn landing_retention_ref(change_id: &str, commit: &str) -> String {
    format!("refs/arc/tree/{change_id}/landing-{commit}")
}

/// The ref that keeps a direct verification's recorded destination commit
/// reachable across target rewinds and Git garbage collection. Named by the
/// commit itself so repeated gate runs at one destination share one pin, and
/// released alongside the change's other verification pins on close when
/// reachable from the integrated commit.
pub fn target_retention_ref(change_id: &str, commit: &str) -> String {
    format!("refs/arc/tree/{change_id}/target-{commit}")
}

/// Where every commit arc holds as evidence of what was read lives.
pub const RETAINED_PREFIX: &str = "refs/arc/retained/";

/// The ref that keeps a commit the ledger cites reachable once a rewrite has
/// replaced it.
///
/// A pin names the commit a change is at now; this names one it was at when
/// something read it. The commit is part of the name, so one subject can hold
/// several and a retry that finds the ref already there has nothing to do.
/// `subject` is the patchset the commit was the head of, or the event that
/// recorded a verdict on it.
pub fn retained_ref(change_id: &str, subject: &str, commit: &str) -> String {
    format!("{RETAINED_PREFIX}{change_id}/{subject}/{commit}")
}

pub fn retained_prefix(change_id: &str) -> String {
    format!("{RETAINED_PREFIX}{change_id}/")
}

/// The object id a ref has when it does not exist, in the width of `like`.
/// A ref transaction created from it creates the ref, and one moving to it
/// deletes the ref.
pub fn absent_oid(like: &str) -> String {
    "0".repeat(like.len())
}

/// Which of these commits no ref reaches. Reflogs are not refs: a commit
/// only a reflog holds is one the next garbage collection takes.
///
/// One walk from every candidate that stops at whatever any ref already
/// reaches, so the cost follows the unreachable part of the history rather
/// than the whole of it. Every candidate has to be a commit this repository
/// holds; [`commits_among`] says which are.
pub fn unreachable_from_refs(cwd: &Path, commits: &[&str]) -> Result<BTreeSet<String>> {
    if commits.is_empty() {
        return Ok(BTreeSet::new());
    }
    let candidates: BTreeSet<&str> = commits.iter().copied().collect();
    // Stdin keeps a long ledger independent of the process argument limit.
    let input = commits
        .iter()
        .map(|commit| format!("{commit}\n"))
        .collect::<String>();
    let out = git_piped(
        cwd,
        &["rev-list", "--stdin", "--not", "--all"],
        input.as_bytes(),
    )?;
    Ok(String::from_utf8(out)?
        .lines()
        .filter(|line| candidates.contains(line))
        .map(str::to_string)
        .collect())
}

/// Every object reachable from a revision.
///
/// One walk answers for every pin at once. A tree recorded as evidence may be
/// any commit's tree in the integrated history, not only the tip's, so
/// comparing against the tip alone would keep pins for trees Git is already
/// holding.
pub fn reachable_objects(cwd: &Path, rev: &str) -> Result<std::collections::HashSet<String>> {
    let listing = git(cwd, &["rev-list", "--objects", rev])?;
    Ok(listing
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

/// All refs under a prefix as (refname, object id) pairs.
pub fn list_refs(cwd: &Path, prefix: &str) -> Result<Vec<(String, String)>> {
    let out = git(
        cwd,
        &["for-each-ref", "--format=%(refname) %(objectname)", prefix],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string()))
        })
        .collect())
}
