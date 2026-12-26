//! Answers to the Git reads a status report makes, gathered for every change
//! a listing reports on by a fixed number of batched Git commands.
//!
//! A listing names what its reports will ask with `prefetch`; each read in
//! `gitio` then takes its answer from here before running Git on its own.
//! Answers are held only while the process shares its reads, which a command
//! does only when it never moves a ref, so a held answer is what Git would
//! still say. A question no batch could answer exactly is left out, and its
//! read runs Git as it would without a listing.

use super::{
    batch_check, batch_check_raw, git, git_piped, read_commits_raw, read_listed_commits,
    MergeOutcome,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

/// The reads a listing's status reports make, by revision as each read
/// is asked.
#[derive(Debug, Default)]
pub struct Wanted {
    /// `(target, head)`: the merge outcome of head into target, and the
    /// messages of every commit in `target..head`.
    pub merges: Vec<(String, String)>,
    /// `(target, head)`: whether either is an ancestor of the other.
    pub ancestry: Vec<(String, String)>,
    /// Worktrees whose cleanliness is read.
    pub worktrees: Vec<PathBuf>,
    /// `(target, base, head)`: the raw author and committer address of every
    /// commit in `target..head`, and in `base..head` where the walk shows the
    /// two ranges are the same commits.
    pub identities: Vec<(String, String, String)>,
}

type Pair = (String, String);
/// `(target, base, head)` as an identity request names them.
type Triple = (String, String, String);
type Messages = Vec<(String, Vec<u8>)>;
/// `(commit, author email, committer email)` for each commit in a range.
pub type Identities = Vec<(String, String, String)>;

#[derive(Default)]
struct Answers {
    merges: HashMap<Pair, MergeOutcome>,
    ancestors: HashMap<Pair, bool>,
    ranges: HashMap<Pair, Messages>,
    common_ancestor_ranges: HashSet<Pair>,
    identities: HashMap<Pair, Identities>,
    changed: HashMap<Pair, Vec<String>>,
    merge_bases: HashMap<Pair, String>,
}

static ANSWERS: OnceLock<Mutex<HashMap<PathBuf, Answers>>> = OnceLock::new();
/// Changed tracked entries and untracked entries, as `status` lists them.
pub type Dirt = (usize, usize);
static DIRT: OnceLock<Mutex<HashMap<PathBuf, Dirt>>> = OnceLock::new();

/// Forget every answer and cleanliness held: a branch moved or a worktree
/// changed since they were read.
pub(super) fn forget() {
    if let Some(answers) = ANSWERS.get() {
        answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
    if let Some(dirt) = DIRT.get() {
        dirt.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

fn with<T>(cwd: &Path, read: impl FnOnce(&mut Answers) -> T) -> T {
    let mut answers = ANSWERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    read(answers.entry(cwd.to_path_buf()).or_default())
}

fn pair(a: &str, b: &str) -> Pair {
    (a.to_string(), b.to_string())
}

/// Answer `wanted` for the repository at `cwd`. Does nothing unless the
/// process shares its reads.
pub fn prefetch(cwd: &Path, wanted: &Wanted) {
    if !crate::store::shares_reads() {
        return;
    }
    let revisions: BTreeSet<&str> = wanted
        .merges
        .iter()
        .chain(&wanted.ancestry)
        .flat_map(|(a, b)| [a.as_str(), b.as_str()])
        .collect();
    let commits = resolve_commits(cwd, revisions.into_iter());
    let resolved = |(a, b): &Pair| Some((commits.get(a)?.clone(), commits.get(b)?.clone()));
    let merges: Vec<(&Pair, Pair)> = wanted
        .merges
        .iter()
        .filter_map(|asked| Some((asked, resolved(asked)?)))
        .collect();
    let ancestry: Vec<(&Pair, Pair)> = wanted
        .ancestry
        .iter()
        .filter_map(|asked| Some((asked, resolved(asked)?)))
        .collect();

    let outcomes = merge_outcomes(cwd, merges.iter().map(|(_, ids)| ids));
    let mut heads_by_target: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (_, (target, head)) in merges.iter().chain(&ancestry) {
        heads_by_target.entry(target).or_default().insert(head);
    }
    let walks: HashMap<&str, Walk> = heads_by_target
        .into_iter()
        .filter_map(|(target, heads)| Some((target, Walk::from(cwd, target, &heads)?)))
        .collect();

    let ranges: Vec<(&Pair, Vec<String>, bool)> = merges
        .iter()
        .filter_map(|(asked, (target, head))| {
            let walk = walks.get(target.as_str())?;
            let line = walk.range(head)?;
            let has_common_ancestor =
                line.is_empty() || !walk.boundary(&walk.reached(head)).is_empty();
            Some((*asked, line, has_common_ancestor))
        })
        .collect();
    let listed: BTreeSet<&str> = ranges
        .iter()
        .flat_map(|(_, commits, _)| commits.iter().map(String::as_str))
        .collect();
    let listed: Vec<&str> = listed.into_iter().collect();
    let read: HashMap<&str, super::RawCommit> = read_listed_commits(cwd, &listed)
        .map(|read| listed.iter().copied().zip(read).collect())
        .unwrap_or_default();

    // Shipped commit identities must read raw objects without following Git
    // replacement refs, matching integration's `--no-replace-objects` guard.
    let raw_identities: Vec<(Pair, Identities)> = if wanted.identities.is_empty() {
        Vec::new()
    } else {
        let identity_revs: BTreeSet<&str> = wanted
            .identities
            .iter()
            .flat_map(|(t, b, h)| [t.as_str(), b.as_str(), h.as_str()])
            .collect();
        let raw_commits = resolve_commits_raw(cwd, identity_revs.into_iter());
        let identities: Vec<(&Triple, [String; 3])> = wanted
            .identities
            .iter()
            .filter_map(|asked| {
                let (target, base, head) = asked;
                Some((
                    asked,
                    [
                        raw_commits.get(target)?.clone(),
                        raw_commits.get(base)?.clone(),
                        raw_commits.get(head)?.clone(),
                    ],
                ))
            })
            .collect();
        let mut raw_heads_by_target: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for (_, [target, _, head]) in &identities {
            raw_heads_by_target.entry(target).or_default().insert(head);
        }
        let raw_walks: HashMap<&str, Walk> = raw_heads_by_target
            .into_iter()
            .filter_map(|(target, heads)| Some((target, Walk::from_raw(cwd, target, &heads)?)))
            .collect();
        // Each request's raw commits, keyed by the ranges they answer.
        let identity_ranges: Vec<(Pair, Vec<&str>)> = identities
            .iter()
            .filter_map(|((target, base, head), [target_id, base_id, head_id])| {
                let walk = raw_walks.get(target_id.as_str())?;
                let reached = walk.reached(head_id);
                let mut answered = vec![(pair(target, head), reached.clone())];
                if base_id == target_id
                    || walk.boundary(&reached) == BTreeSet::from([base_id.as_str()])
                {
                    answered.push((pair(base, head), reached));
                }
                Some(answered)
            })
            .flatten()
            .collect();
        let raw_listed: Vec<&str> = identity_ranges
            .iter()
            .flat_map(|(_, commits)| commits.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let raw_read: HashMap<&str, super::RawCommit> = read_commits_raw(cwd, &raw_listed)
            .map(|read| raw_listed.iter().copied().zip(read).collect())
            .unwrap_or_default();
        identity_ranges
            .into_iter()
            .filter_map(|(asked, commits)| {
                let found: Option<Identities> = commits
                    .iter()
                    .map(|commit| {
                        let raw = raw_read.get(commit)?;
                        Some((
                            commit.to_string(),
                            raw.author.email.clone(),
                            raw.committer.email.clone(),
                        ))
                    })
                    .collect();
                Some((asked, found?))
            })
            .collect()
    };

    with(cwd, |answers| {
        for (asked, ids) in &merges {
            if let Some(outcome) = outcomes.get(ids) {
                answers.merges.insert((*asked).clone(), outcome.clone());
            }
        }
        for ((target, head), (target_id, head_id)) in &merges {
            let walk = walks.get(target_id.as_str());
            if let Some(base) = walk.and_then(|walk| walk.merge_base(head_id)) {
                answers.merge_bases.insert(pair(target, head), base.clone());
                answers.merge_bases.insert(pair(head, target), base);
            }
        }
        for ((target, head), (target_id, head_id)) in &ancestry {
            if let Some(walk) = walks.get(target_id.as_str()) {
                let (forward, backward) = walk.ancestry(head_id);
                answers.ancestors.insert(pair(target, head), forward);
                answers.ancestors.insert(pair(head, target), backward);
            }
        }
        for (asked, commits, has_common_ancestor) in &ranges {
            let read: Option<Messages> = commits
                .iter()
                .map(|commit| Some((commit.clone(), read.get(commit.as_str())?.message.clone())))
                .collect();
            if let Some(read) = read {
                answers.ranges.insert((*asked).clone(), read);
                if *has_common_ancestor {
                    answers.common_ancestor_ranges.insert((*asked).clone());
                }
            }
        }
        for (asked, found) in raw_identities {
            answers.identities.insert(asked, found);
        }
    });

    let dirt = worktree_dirt(cwd, &wanted.worktrees);
    DIRT.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(dirt);
}

/// Answer `git diff --name-only <base>...<head>` for each of `ranges`. Does
/// nothing unless the process shares its reads.
pub fn prefetch_changed_paths(cwd: &Path, ranges: &[Pair]) {
    if !crate::store::shares_reads() || ranges.is_empty() {
        return;
    }
    let changed = super::changed_paths_of(cwd, ranges);
    with(cwd, |answers| answers.changed.extend(changed));
}

pub(super) fn merge_outcome(cwd: &Path, target: &str, head: &str) -> Option<MergeOutcome> {
    with(cwd, |answers| {
        answers.merges.get(&pair(target, head)).cloned()
    })
}

pub(super) fn is_ancestor(cwd: &Path, ancestor: &str, descendant: &str) -> Option<bool> {
    with(cwd, |answers| {
        answers.ancestors.get(&pair(ancestor, descendant)).copied()
    })
}

pub(super) fn range_messages(cwd: &Path, base: &str, head: &str) -> Option<Messages> {
    with(cwd, |answers| {
        answers.ranges.get(&pair(base, head)).cloned()
    })
}

/// Prefetched `target..head` commit messages when the listing walk also proved
/// `target` and `head` share a common ancestor (so `merge-base..head` equals
/// `target..head`).
pub(crate) fn range_messages_since_merge_base(
    cwd: &Path,
    target: &str,
    head: &str,
) -> Option<Messages> {
    with(cwd, |answers| {
        let key = pair(target, head);
        answers
            .common_ancestor_ranges
            .contains(&key)
            .then(|| answers.ranges.get(&key).cloned())
            .flatten()
    })
}

/// The raw author and committer address of each commit in `base..head`.
pub(crate) fn range_identities(cwd: &Path, base: &str, head: &str) -> Option<Identities> {
    with(cwd, |answers| {
        answers.identities.get(&pair(base, head)).cloned()
    })
}

pub(super) fn changed_paths(cwd: &Path, base: &str, head: &str) -> Option<Vec<String>> {
    with(cwd, |answers| {
        answers.changed.get(&pair(base, head)).cloned()
    })
}

/// `git merge-base <a> <b>` for a target and a head a listing asked about.
pub(super) fn merge_base(cwd: &Path, a: &str, b: &str) -> Option<String> {
    with(cwd, |answers| answers.merge_bases.get(&pair(a, b)).cloned())
}

/// Only a missing path or a non-directory ancestor rules out a checkout.
/// Unexpected content at the recorded path itself still needs inspection.
#[derive(PartialEq, Eq)]
pub(crate) enum WorktreePath {
    Directory,
    Absent,
    Unreadable,
}

pub(crate) fn worktree_path(path: &Path) -> WorktreePath {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match path.metadata() {
        Ok(meta) if meta.is_dir() => WorktreePath::Directory,
        Err(error) if matches!(error.kind(), NotFound | NotADirectory) => WorktreePath::Absent,
        _ => WorktreePath::Unreadable,
    }
}

pub(super) fn is_clean(worktree: &Path) -> Option<bool> {
    dirt(worktree).map(|dirt| dirt == (0, 0))
}

/// What `status` lists in a worktree a listing asked about. An untracked
/// directory is one entry.
pub(crate) fn dirt(worktree: &Path) -> Option<Dirt> {
    DIRT.get()?
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(worktree)
        .copied()
}

/// The commit each revision names, from one `cat-file --batch-check`.
fn resolve_commits<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
) -> HashMap<String, String> {
    resolve_commits_with(cwd, revisions, false)
}

/// The raw commit each revision names, ignoring Git replacement refs.
fn resolve_commits_raw<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
) -> HashMap<String, String> {
    resolve_commits_with(cwd, revisions, true)
}

fn resolve_commits_with<'a>(
    cwd: &Path,
    revisions: impl Iterator<Item = &'a str>,
    no_replace_objects: bool,
) -> HashMap<String, String> {
    let names: Vec<String> = revisions.map(|rev| format!("{rev}^{{commit}}")).collect();
    if !no_replace_objects
        && !names.is_empty()
        && names.iter().all(|name| {
            !super::is_cwd_sensitive_spec(name.as_bytes()) && !name.contains(['\n', '\r', '\0'])
        })
    {
        if let Some(resolved) = super::with_object_reader(cwd, |reader| {
            let mut resolved = HashMap::new();
            for name in &names {
                if let super::ObjectInfo::Found { id, kind } = reader.info(name.as_bytes())? {
                    if kind == "commit" {
                        resolved.insert(name.strip_suffix("^{commit}")?.to_string(), id);
                    }
                }
            }
            Some(resolved)
        }) {
            return resolved;
        }
    }
    let checked = if no_replace_objects {
        batch_check_raw(cwd, names.iter().map(String::as_str))
    } else {
        batch_check(cwd, names.iter().map(String::as_str))
    };
    checked
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(name, answer)| {
            let (id, kind) = answer.split_once(' ')?;
            let rev = name.strip_suffix("^{commit}")?;
            (kind == "commit").then(|| (rev.to_string(), id.to_string()))
        })
        .collect()
}

/// Each merge's outcome from one `merge-tree --stdin`, which answers every
/// merge with its status (`1` clean, `0` conflicted), the tree, and the
/// conflicted entries, each field ending in NUL and each merge in an empty
/// field. A run that fails answers none of them.
fn merge_outcomes<'a>(
    cwd: &Path,
    merges: impl Iterator<Item = &'a Pair>,
) -> HashMap<Pair, MergeOutcome> {
    let merges: Vec<&Pair> = merges.collect::<BTreeSet<_>>().into_iter().collect();
    if merges.is_empty() {
        return HashMap::new();
    }
    let input: String = merges
        .iter()
        .map(|(target, head)| format!("{target} {head}\n"))
        .collect();
    let Ok(output) = git_piped(
        cwd,
        &["merge-tree", "--write-tree", "--no-messages", "--stdin"],
        input.as_bytes(),
    ) else {
        return HashMap::new();
    };
    let mut fields = output.split(|byte| *byte == 0);
    let mut outcomes = HashMap::new();
    for merge in merges {
        let (Some(status), Some(tree)) = (fields.next(), fields.next()) else {
            return HashMap::new();
        };
        let conflicts = match status {
            b"1" => false,
            b"0" => true,
            _ => return HashMap::new(),
        };
        if fields.by_ref().any(<[u8]>::is_empty) {
            let tree = String::from_utf8_lossy(tree).trim().to_string();
            if tree.is_empty() {
                return HashMap::new();
            }
            outcomes.insert(
                merge.clone(),
                MergeOutcome {
                    conflicts,
                    tree: (!conflicts).then_some(tree),
                },
            );
        } else {
            return HashMap::new();
        }
    }
    outcomes
}

/// Every commit some head reaches and the target does not, with its parents,
/// from one `rev-list --parents`.
///
/// Every commit on a path from a head down to the target descends from the
/// target, so none of them is reachable from it: the target is an ancestor
/// of a head exactly when a commit this walk lists from that head names it as
/// a parent. A head the walk does not list is reachable from the target.
struct Walk {
    target: String,
    parents: HashMap<String, Vec<String>>,
}

impl Walk {
    fn from(cwd: &Path, target: &str, heads: &BTreeSet<&str>) -> Option<Walk> {
        Self::from_with(cwd, target, heads, false)
    }

    fn from_raw(cwd: &Path, target: &str, heads: &BTreeSet<&str>) -> Option<Walk> {
        Self::from_with(cwd, target, heads, true)
    }

    fn from_with(
        cwd: &Path,
        target: &str,
        heads: &BTreeSet<&str>,
        no_replace_objects: bool,
    ) -> Option<Walk> {
        let mut input: String = heads.iter().map(|head| format!("{head}\n")).collect();
        input.push_str(&format!("^{target}\n"));
        let args: &[&str] = if no_replace_objects {
            &["--no-replace-objects", "rev-list", "--parents", "--stdin"]
        } else {
            &["rev-list", "--parents", "--stdin"]
        };
        let listed = git_piped(cwd, args, input.as_bytes()).ok()?;
        let parents = String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let mut ids = line.split_whitespace().map(str::to_string);
                Some((ids.next()?, ids.collect()))
            })
            .collect();
        Some(Walk {
            target: target.to_string(),
            parents,
        })
    }

    /// The commits `head` reaches in this walk, `head` first.
    fn reached<'a>(&'a self, head: &'a str) -> Vec<&'a str> {
        let mut seen = HashSet::new();
        let mut pending = vec![head];
        let mut reached = Vec::new();
        while let Some(commit) = pending.pop() {
            if let Some(parents) = self.parents.get(commit) {
                if seen.insert(commit) {
                    reached.push(commit);
                    pending.extend(parents.iter().map(String::as_str));
                }
            }
        }
        reached
    }

    /// The commits outside this walk that `reached` names as parents: every
    /// commit `head` reaches and the target does not is in `reached`, and
    /// every other commit it reaches is reachable from one of these. When
    /// they are exactly one commit, `<that commit>..<head>` is `reached`.
    fn boundary<'a>(&'a self, reached: &[&'a str]) -> BTreeSet<&'a str> {
        reached
            .iter()
            .flat_map(|commit| self.parents[*commit].iter().map(String::as_str))
            .filter(|parent| !self.parents.contains_key(*parent))
            .collect()
    }

    /// The merge base of the target and `head`, when the walk leaves one
    /// candidate. Everything both reach is reachable from the boundary, so a
    /// boundary of one commit is the best common ancestor.
    fn merge_base(&self, head: &str) -> Option<String> {
        if !self.parents.contains_key(head) {
            return Some(head.to_string());
        }
        let boundary = self.boundary(&self.reached(head));
        let mut candidates = boundary.into_iter();
        let base = candidates.next()?;
        candidates.next().is_none().then(|| base.to_string())
    }

    /// Whether the target is an ancestor of `head`, and whether `head` is an
    /// ancestor of the target, as `merge-base --is-ancestor` answers each.
    fn ancestry(&self, head: &str) -> (bool, bool) {
        if head == self.target {
            return (true, true);
        }
        let forward = self
            .reached(head)
            .into_iter()
            .any(|commit| self.parents[commit].contains(&self.target));
        (forward, !self.parents.contains_key(head))
    }

    /// `rev-list --reverse <target>..<head>`, when the range is one line of
    /// history: then every order Git could walk it in is that line's. A range
    /// with a merge inside it is left to Git.
    fn range(&self, head: &str) -> Option<Vec<String>> {
        let reached = self.reached(head);
        let members: HashSet<&str> = reached.iter().copied().collect();
        let mut line = Vec::with_capacity(reached.len());
        let mut next = self.parents.contains_key(head).then_some(head);
        while let Some(commit) = next {
            line.push(commit.to_string());
            let mut inside = self.parents[commit]
                .iter()
                .map(String::as_str)
                .filter(|parent| members.contains(parent));
            next = inside.next();
            if inside.next().is_some() {
                return None;
            }
        }
        if line.len() != members.len() {
            return None;
        }
        line.reverse();
        Some(line)
    }
}

/// How many entries `status --porcelain` lists in each worktree, from one
/// `for-each-repo` that runs `status --porcelain=v2 --branch` in each in
/// turn. Every run begins with its `# branch.oid` header, which no entry line
/// can, so the output splits into one answer per worktree in the order they
/// were named. A path that cannot be one configuration value, or a different
/// number of answers than worktrees, answers none. A run that fails, or that
/// met something Git could not read, does not say for which worktree, so then each is asked alone and the ones that cannot be read are left out.
fn worktree_dirt(cwd: &Path, worktrees: &[PathBuf]) -> HashMap<PathBuf, Dirt> {
    const KEY: &str = "arc.listing-worktree";
    let worktrees: Vec<&PathBuf> = worktrees
        .iter()
        .filter(|path| super::explicit_bare_checkout(path).is_none())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut args = Vec::new();
    for worktree in &worktrees {
        match worktree.to_str() {
            Some(path) if !path.contains(['\n', '\r', '\0']) => {
                args.push("-c".to_string());
                args.push(format!("{KEY}={path}"));
            }
            _ => return HashMap::new(),
        }
    }
    if worktrees.is_empty() {
        return HashMap::new();
    }
    args.push("for-each-repo".to_string());
    args.push(format!("--config={KEY}"));
    args.extend(["--", "status", "--porcelain=v2", "--branch"].map(str::to_string));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let answers = match super::status_text(cwd, &args) {
        Ok(output) => status_counts(&output),
        Err(_) => {
            return worktrees
                .into_iter()
                .filter_map(|worktree| {
                    let args = ["status", "--porcelain=v2", "--branch"];
                    let output = super::status_text(worktree, &args).ok()?;
                    Some((worktree.clone(), *status_counts(&output)?.first()?))
                })
                .collect();
        }
    };
    match answers {
        Some(answers) if answers.len() == worktrees.len() => {
            worktrees.into_iter().cloned().zip(answers).collect()
        }
        _ => HashMap::new(),
    }
}

/// The entries each `status --porcelain=v2 --branch` run in `output` lists.
fn status_counts(output: &str) -> Option<Vec<Dirt>> {
    let mut answers: Vec<Dirt> = Vec::new();
    for line in output.lines() {
        if line.starts_with("# branch.oid ") {
            answers.push((0, 0));
        } else if !line.starts_with("# ") && !line.is_empty() {
            let (changed, untracked) = answers.last_mut()?;
            if line.starts_with("? ") {
                *untracked += 1;
            } else {
                *changed += 1;
            }
        }
    }
    Some(answers)
}

/// How far a target moved past a head's base, and whether the two sides can
/// hold the same commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Drift {
    /// `rev-list --count <base>..<target>`.
    pub ahead: usize,
    /// Whether some commit only the head reaches and some commit only the
    /// target reaches touch one path in common, spelled without its white
    /// space as a patch-id spells it. An absorbed commit touches the same
    /// paths on both sides, whatever later commits did to them, so `git
    /// cherry` finds none where this is false.
    pub shares_a_path: bool,
}

/// The drift of each `(base, head)` against `target`, from a fixed number of
/// Git commands however many bases and heads there are. A pair naming a
/// commit that cannot be read is left out.
pub(crate) fn drifts(cwd: &Path, target: &str, pairs: &BTreeSet<Pair>) -> HashMap<Pair, Drift> {
    read_drifts(cwd, target, pairs).unwrap_or_default()
}

/// The paths of the commits in `only` that are not in `other`.
fn touched<'a>(
    paths: &'a HashMap<&'a str, Vec<String>>,
    only: &HashSet<&'a str>,
    other: &HashSet<&'a str>,
) -> HashSet<&'a str> {
    only.difference(other)
        .filter_map(|commit| paths.get(commit))
        .flatten()
        .map(String::as_str)
        .collect()
}

/// A listed path without its white space, printed or escaped in quotes.
fn without_white_space(path: &str) -> String {
    let Some(quoted) = path.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return path.split_whitespace().collect();
    };
    let mut chars = quoted.chars();
    let mut name = String::with_capacity(quoted.len());
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            // Consume each escape once, including a literal backslash.
            match chars.next() {
                Some('t' | 'n' | 'v' | 'f' | 'r') => continue,
                Some(escaped) => {
                    name.push('\\');
                    name.push(escaped);
                }
                None => name.push('\\'),
            }
        } else if !ch.is_whitespace() {
            name.push(ch);
        }
    }
    name
}

fn read_drifts(cwd: &Path, target: &str, pairs: &BTreeSet<Pair>) -> Option<HashMap<Pair, Drift>> {
    let names = pairs
        .iter()
        .flat_map(|(base, head)| [base.as_str(), head.as_str()])
        .chain([target]);
    let ids = resolve_commits(cwd, names);
    let target = ids.get(target)?;
    let known: Vec<(&Pair, &String, &String)> = pairs
        .iter()
        .filter_map(|asked| Some((asked, ids.get(&asked.0)?, ids.get(&asked.1)?)))
        .collect();
    let bases: BTreeSet<&str> = known.iter().map(|(_, base, _)| base.as_str()).collect();
    // Every base reaches the floor, so what the floor reaches is on neither
    // side of any pair.
    let floor = match bases.len() {
        0 => return None,
        1 => bases.first()?.to_string(),
        _ => {
            let mut args = vec!["merge-base", "--octopus"];
            args.extend(&bases);
            git(cwd, &args).ok()?.lines().next()?.to_string()
        }
    };
    let tips: BTreeSet<&str> = known
        .iter()
        .flat_map(|(_, base, head)| [base.as_str(), head.as_str()])
        .chain([target.as_str()])
        .collect();
    let walk = Walk::from(cwd, &floor, &tips)?;
    let single: String = walk
        .parents
        .iter()
        .filter(|(_, parents)| parents.len() < 2)
        .map(|(commit, _)| format!("{commit}\n"))
        .collect();
    // A control character in a path is printed quoted, so only a header can
    // begin with one.
    let args = [
        "diff-tree",
        "--stdin",
        "-r",
        "--root",
        "--no-renames",
        "--name-only",
        "--format=%x01%H",
    ];
    let listed = git_piped(cwd, &args, single.as_bytes()).ok()?;
    let listed = String::from_utf8_lossy(&listed);
    // A commit that changes nothing is not listed, and matches another such.
    let mut paths: HashMap<&str, Vec<String>> = single
        .lines()
        .map(|commit| (commit, vec![String::new()]))
        .collect();
    let mut commit = None;
    for line in listed.lines().filter(|line| !line.is_empty()) {
        if let Some(id) = line.strip_prefix('\u{1}') {
            paths.insert(id, Vec::new());
            commit = Some(id);
        } else {
            paths.get_mut(commit?)?.push(without_white_space(line));
        }
    }
    let reached = |tip: &str| -> HashSet<&str> {
        let tip = walk.parents.get_key_value(tip).map(|(tip, _)| tip.as_str());
        tip.map(|tip| walk.reached(tip).into_iter().collect())
            .unwrap_or_default()
    };
    let on_target = reached(target);
    Some(
        known
            .into_iter()
            .map(|(asked, base, head)| {
                let on_head = reached(head);
                let drift = Drift {
                    ahead: on_target.difference(&reached(base)).count(),
                    shares_a_path: !touched(&paths, &on_head, &on_target)
                        .is_disjoint(&touched(&paths, &on_target, &on_head)),
                };
                (asked.clone(), drift)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
