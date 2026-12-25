use super::*;

/// File-type bits of a Git tree entry mode (`S_IFMT` and its four Git types).
pub(super) const TREE_MODE_TYPE_MASK: u32 = 0o170000;

pub(super) const TREE_MODE_DIR: u32 = 0o040000;

pub(super) const TREE_MODE_REG: u32 = 0o100000;

pub(super) const TREE_MODE_SYMLINK: u32 = 0o120000;

pub(super) const TREE_MODE_GITLINK: u32 = 0o160000;

/// Outcome of walking raw Git tree objects for `path` at a full commit/tree OID.
pub(super) enum TreeEntry {
    /// Entry exists in its parent tree (its blob object need not be present).
    Present { mode: u32, oid: String },
    /// Every ancestor tree object was present and parsed cleanly, and `path` is
    /// absent (or an intermediate component is not a directory).
    Absent,
    /// The commit, root tree, or an intermediate subtree is missing/unreadable,
    /// or `path` is not a plain repo-relative path; absence is not proven.
    Unavailable,
}

/// Locate one direct child entry named `wanted` in a raw Git tree object.
/// Returns `None` if the tree bytes are malformed, `Some(None)` if every entry
/// parsed cleanly and `wanted` is absent, or `Some(Some((mode, oid_hex)))`.
pub(super) fn find_tree_entry(
    mut bytes: &[u8],
    oid_bytes: usize,
    wanted: &[u8],
) -> Option<Option<(u32, String)>> {
    let mut found = None;
    while !bytes.is_empty() {
        let space = bytes.iter().position(|b| *b == b' ')?;
        let mode_str = std::str::from_utf8(&bytes[..space]).ok()?;
        if mode_str.is_empty() || !mode_str.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        bytes = &bytes[space + 1..];
        let nul = bytes.iter().position(|b| *b == 0)?;
        let name = &bytes[..nul];
        bytes = &bytes[nul + 1..];
        if bytes.len() < oid_bytes {
            return None;
        }
        let oid = &bytes[..oid_bytes];
        bytes = &bytes[oid_bytes..];
        if name == wanted {
            found = Some((mode, hex::encode(oid)));
        }
    }
    Some(found)
}

/// Walk `path` through the present tree objects of full OID `rev` using the
/// open `cat-file --batch-command -Z` reader. Distinguishes proven tree-entry
/// absence from missing blobs, missing subtrees, and nonexistent commits.
pub(super) fn lookup_tree_entry(cwd: &Path, rev: &str, path: &str) -> TreeEntry {
    if !is_object_id(rev) || path.is_empty() || path.contains('\0') {
        return TreeEntry::Unavailable;
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return TreeEntry::Unavailable;
    }
    let oid_bytes = rev.len() / 2;
    let root_spec = format!("{rev}^{{tree}}");
    let mut current_tree = match batch_contents(cwd, root_spec.as_bytes()) {
        Some(Object::Found { kind, bytes }) if kind == "tree" => bytes,
        _ => return TreeEntry::Unavailable,
    };
    let (dirs, leaf) = segments.split_at(segments.len() - 1);
    for dir in dirs {
        match find_tree_entry(&current_tree, oid_bytes, dir.as_bytes()) {
            None => return TreeEntry::Unavailable,
            Some(None) => return TreeEntry::Absent,
            Some(Some((mode, oid))) => match mode & TREE_MODE_TYPE_MASK {
                TREE_MODE_DIR => match batch_contents(cwd, oid.as_bytes()) {
                    Some(Object::Found { kind, bytes }) if kind == "tree" => current_tree = bytes,
                    _ => return TreeEntry::Unavailable,
                },
                TREE_MODE_REG | TREE_MODE_SYMLINK | TREE_MODE_GITLINK => {
                    return TreeEntry::Absent;
                }
                _ => return TreeEntry::Unavailable,
            },
        }
    }
    match find_tree_entry(&current_tree, oid_bytes, leaf[0].as_bytes()) {
        None => TreeEntry::Unavailable,
        Some(None) => TreeEntry::Absent,
        Some(Some((mode, oid))) => TreeEntry::Present { mode, oid },
    }
}

/// Whether a path argument in `<rev>:<path>` is relative to the caller's
/// working subdirectory (`./...`, `../...`, `.`, or `..`).
pub(super) fn is_cwd_sensitive_path(path: &str) -> bool {
    is_cwd_sensitive_path_bytes(path.as_bytes())
}

pub(super) fn is_cwd_sensitive_path_bytes(path: &[u8]) -> bool {
    matches!(path, b"." | b"..")
        || path.starts_with(b"./")
        || path.starts_with(b"../")
        || path.starts_with(b".^")
        || path.starts_with(b"..^")
}

pub(super) fn file_at_uncached(cwd: &Path, object: &str) -> Result<Option<String>> {
    let out = git_command_for(cwd)
        .args(["rev-parse", "--verify", "-q", object])
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    if !out.status.success() {
        bail!(
            "git rev-parse --verify -q {object} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let blob = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let bytes = blob_bytes(cwd, &blob)?;
    let text = String::from_utf8(bytes).with_context(|| format!("{object} is not UTF-8"))?;
    Ok(Some(text))
}

/// A tracked file's text as committed at `rev`, or `None` when that revision
/// holds no such path.
pub fn file_at(cwd: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    if is_cwd_sensitive_spec(rev.as_bytes()) || is_cwd_sensitive_path(path) {
        return file_at_uncached(cwd, &format!("{rev}:{path}"));
    }
    let resolved = if is_object_id(rev) {
        rev.to_owned()
    } else {
        let Some(id) = ref_value(cwd, rev)? else {
            return Ok(None);
        };
        id
    };
    let rev = resolved.as_str();
    let immutable = is_object_id(rev);
    answers::maybe_cached_text(cwd, &["file_at", rev, path], immutable, || {
        let object = format!("{rev}:{path}");
        if let Some(answer) = batch_contents(cwd, object.as_bytes()) {
            match answer {
                Object::Missing => {
                    // Prove absence from the actual tree entries rather than
                    // assuming a `missing` response means the path is absent:
                    // missing loose blobs, missing subtrees, or a commit
                    // arriving concurrently all report `missing` here.
                    match lookup_tree_entry(cwd, rev, path) {
                        TreeEntry::Absent => return Ok((None, immutable)),
                        TreeEntry::Present { mode, oid }
                            if matches!(
                                mode & TREE_MODE_TYPE_MASK,
                                TREE_MODE_REG | TREE_MODE_SYMLINK
                            ) =>
                        {
                            // Entry exists in the tree: either the commit
                            // arrived concurrently or its blob is unavailable
                            // (which errors rather than hiding the file).
                            let bytes = blob_bytes(cwd, &oid)?;
                            let text = String::from_utf8(bytes)
                                .with_context(|| format!("{object} is not UTF-8"))?;
                            return Ok((Some(text), immutable));
                        }
                        TreeEntry::Present { .. } | TreeEntry::Unavailable => {}
                    }
                }
                Object::Found { kind, bytes } if kind == "blob" => {
                    let text = String::from_utf8(bytes)
                        .with_context(|| format!("{object} is not UTF-8"))?;
                    return Ok((Some(text), true));
                }
                Object::Found { .. } | Object::Submodule => {}
            }
        }
        let found = file_at_uncached(cwd, &object)?;
        // Never cache a negative fallback without tree-entry proof.
        let cache = found.is_some();
        Ok((found, cache))
    })
}

/// A blob's bytes, exactly as the object store holds them.
pub fn blob_bytes(cwd: &Path, blob: &str) -> Result<Vec<u8>> {
    if is_cwd_sensitive_spec(blob.as_bytes()) {
        return git_bytes(cwd, &["cat-file", "blob", blob]);
    }
    let resolved = if is_object_id(blob) {
        blob.to_owned()
    } else {
        ref_value(cwd, blob)?.unwrap_or_else(|| blob.to_owned())
    };
    Ok(answers::optional_bytes(
        cwd,
        &["blob_bytes", &resolved],
        is_object_id(&resolved),
        || {
            if let Some(Object::Found { kind, bytes }) = batch_contents(cwd, resolved.as_bytes()) {
                if kind == "blob" {
                    return Ok(Some(bytes));
                }
            }
            git_bytes(cwd, &["cat-file", "blob", &resolved]).map(Some)
        },
    )?
    .expect("blob reads return bytes"))
}

/// Git's raw output, for the callers that read objects rather than text.
#[track_caller]
pub(crate) fn git_bytes(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = git_command_for(cwd);
    command.args(args).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}
