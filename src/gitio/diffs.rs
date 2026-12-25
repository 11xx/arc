use super::*;

/// One entry from `git diff-tree --raw --no-renames --no-abbrev -r -z`,
/// preserving raw path bytes so non-UTF-8 Git pathnames are never dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTreeDiffEntry {
    pub old_mode: String,
    pub new_mode: String,
    pub old_oid: String,
    pub new_oid: String,
    pub path: Vec<u8>,
}

pub(super) fn parse_raw_tree_diff(raw: &[u8]) -> Result<Vec<RawTreeDiffEntry>> {
    let mut parts = raw.split(|&b| b == 0);
    let mut entries = Vec::new();
    while let Some(header) = parts.next() {
        if header.is_empty() {
            continue;
        }
        let header_str = std::str::from_utf8(header)
            .context("invalid UTF-8 in git diff-tree --raw metadata header")?;
        let rest = header_str
            .strip_prefix(':')
            .with_context(|| format!("unexpected git diff-tree --raw header: {header_str}"))?;
        let mut fields = rest.split_whitespace();
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(_status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            bail!("incomplete git diff-tree --raw header: {header_str}");
        };
        let path = parts
            .next()
            .filter(|slice| !slice.is_empty())
            .with_context(|| {
                format!("missing path after git diff-tree --raw header: {header_str}")
            })?;
        entries.push(RawTreeDiffEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            path: path.to_vec(),
        });
    }
    Ok(entries)
}

/// Raw tree entries changed by `commit` relative to its first parent (or the
/// empty tree for a root commit), preserving non-UTF-8 path bytes.
pub fn commit_raw_tree_diff(cwd: &Path, commit: &str) -> Result<Vec<RawTreeDiffEntry>> {
    let raw = git_bytes(
        cwd,
        &[
            "diff-tree",
            "--raw",
            "--root",
            "--no-commit-id",
            "--no-renames",
            "--no-abbrev",
            "-r",
            "-z",
            "-m",
            "--first-parent",
            commit,
        ],
    )?;
    parse_raw_tree_diff(&raw)
}

/// Raw tree entries differing between `left` and `right`, preserving non-UTF-8
/// path bytes.
pub fn raw_tree_diff_between(cwd: &Path, left: &str, right: &str) -> Result<Vec<RawTreeDiffEntry>> {
    let raw = git_bytes(
        cwd,
        &[
            "diff-tree",
            "--raw",
            "--no-commit-id",
            "--no-renames",
            "--no-abbrev",
            "-r",
            "-z",
            left,
            right,
        ],
    )?;
    parse_raw_tree_diff(&raw)
}

/// Derived diff footprint (`files`, `insertions`, `deletions`, and sorted
/// repo-relative UTF-8 lossy `paths`) of a patchset's own diff
/// (`merge_base(base, head)..head`) via `git diff --numstat --no-renames`.
pub fn patchset_footprint(
    cwd: &Path,
    base: &str,
    head: &str,
) -> Result<crate::model::PatchsetFootprint> {
    let mb = merge_base(cwd, base, head)?;
    diff_footprint_between(cwd, &mb, head)
}

/// Derived diff footprint between two commits or trees via
/// `git diff -z --numstat --no-renames`.
pub fn diff_footprint_between(
    cwd: &Path,
    left: &str,
    right: &str,
) -> Result<crate::model::PatchsetFootprint> {
    let raw = git_bytes(
        cwd,
        &[
            "-c",
            "diff.relative=false",
            "diff",
            "-z",
            "--numstat",
            "--no-renames",
            left,
            right,
        ],
    )?;
    parse_numstat_z(&raw)
}

pub(super) fn parse_numstat_z(raw: &[u8]) -> Result<crate::model::PatchsetFootprint> {
    let mut insertions: u64 = 0;
    let mut deletions: u64 = 0;
    let mut paths = BTreeSet::new();
    for record in raw.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(3, |&byte| byte == b'\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Ok(count) = std::str::from_utf8(added)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or(())
        {
            insertions = insertions.saturating_add(count);
        }
        if let Ok(count) = std::str::from_utf8(deleted)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or(())
        {
            deletions = deletions.saturating_add(count);
        }
        paths.insert(String::from_utf8_lossy(path).into_owned());
    }
    let paths: Vec<String> = paths.into_iter().collect();
    Ok(crate::model::PatchsetFootprint {
        files: paths.len(),
        insertions,
        deletions,
        paths,
    })
}

/// Equal old and new entries on every changed path prove an identical edit,
/// including modes, deletions, binary content and submodule identities.
pub(crate) fn identical_change_diff(
    cwd: &Path,
    old_base: &str,
    old_head: &str,
    new_base: &str,
    new_head: &str,
) -> Result<bool> {
    let original = raw_tree_diff_between(cwd, old_base, old_head)?;
    Ok(!original.is_empty() && original == raw_tree_diff_between(cwd, new_base, new_head)?)
}

/// A fallback may run Git hooks and user configuration. Match each
/// straight-line commit as well as the aggregate edit before using its
/// result to carry an approval.
pub(crate) fn identical_fallback_replay(
    cwd: &Path,
    old_base: &str,
    old_head: &str,
    new_base: &str,
    new_head: &str,
) -> Result<bool> {
    let old = range_commits_with_parents(cwd, old_base, old_head)?;
    let new = range_commits_with_parents(cwd, new_base, new_head)?;
    if old.is_empty() || old.len() != new.len() {
        return Ok(false);
    }
    let mut old_parent = old_base;
    let mut new_parent = new_base;
    for ((before, before_parents), (after, after_parents)) in old.iter().zip(&new) {
        if before_parents.len() != 1
            || before_parents[0] != old_parent
            || after_parents.len() != 1
            || after_parents[0] != new_parent
            || !identical_change_diff(cwd, old_parent, before, new_parent, after)?
        {
            return Ok(false);
        }
        old_parent = before;
        new_parent = after;
    }
    Ok(old_parent == old_head && new_parent == new_head)
}

/// Zero-context unified diff bytes between two Git blob object ids, pinned
/// against user diff configuration so hunk boundaries are deterministic.
pub fn diff_blobs_u0(cwd: &Path, left_oid: &str, right_oid: &str) -> Result<Vec<u8>> {
    git_bytes(
        cwd,
        &[
            "-c",
            "diff.interHunkContext=0",
            "-c",
            "diff.algorithm=myers",
            "-c",
            "diff.renames=false",
            "-c",
            "core.autocrlf=false",
            "diff",
            "-U0",
            "--inter-hunk-context=0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            left_oid,
            right_oid,
        ],
    )
}

/// Raw bytes of a Git blob object id.
pub fn read_blob(cwd: &Path, oid: &str) -> Result<Vec<u8>> {
    git_bytes(cwd, &["cat-file", "blob", oid])
}

/// Commits in `from..to` in reverse topological order, each paired with its
/// parent commit ids.
pub fn range_commits_with_parents(
    cwd: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<(String, Vec<String>)>> {
    let range = format!("{from}..{to}");
    let out = git(
        cwd,
        &["rev-list", "--topo-order", "--reverse", "--parents", &range],
    )?;
    let mut commits = Vec::new();
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        let Some(commit) = parts.next() else {
            continue;
        };
        let parents = parts.map(str::to_string).collect();
        commits.push((commit.to_string(), parents));
    }
    Ok(commits)
}

/// The stable patch id of the combined diff from `base` to `head`, or `None`
/// when both commits carry the same tree.
pub fn range_patch_id(cwd: &Path, base: &str, head: &str) -> Result<Option<String>> {
    let diff = git_bytes(
        cwd,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--full-index",
            base,
            head,
        ],
    )?;
    let out = git_piped(cwd, &["patch-id", "--stable"], &diff)?;
    Ok(String::from_utf8(out)?
        .split_whitespace()
        .next()
        .map(str::to_string))
}

/// Every commit in `base..head`, parents before children.
pub fn range_commits(cwd: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    let out = git(
        cwd,
        &[
            "rev-list",
            "--topo-order",
            "--reverse",
            &format!("{base}..{head}"),
        ],
    )?;
    Ok(out.lines().map(str::to_string).collect())
}
