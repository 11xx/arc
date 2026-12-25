use super::*;

/// The paths `git diff --name-only <base>...<head>` lists for each range,
/// keyed by the range. One `cat-file --batch-check` resolves every revision,
/// one `rev-list --parents` reads the history the heads reach, and one
/// `diff-tree --stdin` diffs every range whose base its head reaches, where
/// the merge base is the base itself. Any other range is diffed on its own.
/// A range Git cannot diff is absent.
pub fn changed_paths_of(
    cwd: &Path,
    ranges: &[(String, String)],
) -> std::collections::HashMap<(String, String), Vec<String>> {
    if !crate::store::shares_reads() || !answers::reads_are_stable() {
        return read_changed_paths_of(cwd, ranges);
    }
    let held = RANGE_PATHS.get_or_init(Default::default);
    let mut answers = std::collections::HashMap::new();
    let mut unread = Vec::new();
    {
        let held = held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for range in ranges {
            match held.get(&(cwd.to_path_buf(), range.clone())) {
                Some(paths) => {
                    answers.insert(range.clone(), paths.clone());
                }
                None => unread.push(range.clone()),
            }
        }
    }
    if unread.is_empty() {
        return answers;
    }
    let read = read_changed_paths_of(cwd, &unread);
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(
            read.iter()
                .filter(|((base, head), _)| is_object_id(base) && is_object_id(head))
                .map(|(range, paths)| ((cwd.to_path_buf(), range.clone()), paths.clone())),
        );
    answers.extend(read);
    answers
}

/// Whether `name` is a full object ID, which names one object forever,
/// unlike a branch or an abbreviation.
pub(super) fn is_object_id(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What `changed_paths_of` answered for each checkout and range of two full
/// object IDs while the process shares its reads. Git writes preserve these
/// answers; project commands and explicit refreshes discard them and their
/// object streams because replacement refs can alter a full revision's view.
pub(super) static RANGE_PATHS: std::sync::OnceLock<std::sync::Mutex<RangePaths>> =
    std::sync::OnceLock::new();

/// The paths each range touches, by the directory it was read in.
pub(super) type RangePaths = std::collections::HashMap<(PathBuf, (String, String)), Vec<String>>;

/// Forget every answer held from Git that a moved branch or a changed
/// worktree alters: objects, command output, merge and ancestry answers, and
/// worktree cleanliness. For a reader that stays up while the repositories
/// move.
pub(crate) fn forget_answers() {
    answers::forget();
    forget_shared_answers();
    forget_object_history();
}

pub(super) fn forget_object_history() {
    if let Some(paths) = RANGE_PATHS.get() {
        paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
    close_object_readers();
}

pub(super) fn forget_shared_answers() {
    listing::forget();
    close_object_readers();
}

/// End every `cat-file --batch` reader the process keeps, and reap each, so
/// a reader that stays up holds no Git process between its reads. The next
/// lookup in a checkout starts its reader again.
pub(crate) fn close_object_readers() {
    let Some(readers) = OBJECT_READERS.get() else {
        return;
    };
    let slots: Vec<ObjectReaderSlot> = readers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain()
        .map(|(_, slot)| slot)
        .collect();
    for slot in slots {
        let mut state = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.retired = true;
        state.reader.take();
    }
}

pub(super) fn read_changed_paths_of(
    cwd: &Path,
    ranges: &[(String, String)],
) -> std::collections::HashMap<(String, String), Vec<String>> {
    let mut answers = std::collections::HashMap::new();
    let mut alone: Vec<&(String, String)> = Vec::new();
    let mut batched: Vec<(&(String, String), String, String)> = Vec::new();
    let names: BTreeSet<String> = ranges
        .iter()
        .flat_map(|(base, head)| {
            [
                format!("{base}^{{commit}}"),
                format!("{head}^{{commit}}"),
                format!("{base}^{{tree}}"),
                format!("{head}^{{tree}}"),
            ]
        })
        .collect();
    let resolved: std::collections::HashMap<String, String> =
        batch_check(cwd, names.iter().map(String::as_str))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, answer)| {
                let (id, kind) = answer.split_once(' ')?;
                matches!(kind, "commit" | "tree").then(|| (name, id.to_string()))
            })
            .collect();
    let commit = |rev: &str| resolved.get(&format!("{rev}^{{commit}}"));
    let tree = |rev: &str| resolved.get(&format!("{rev}^{{tree}}"));
    let heads: BTreeSet<&String> = ranges.iter().filter_map(|(_, head)| commit(head)).collect();
    // With a common base, no ancestor of it can prove a path back to it.
    // Keep the boundary edges but avoid retaining the entire older history.
    let boundary = ranges
        .first()
        .and_then(|(base, _)| commit(base))
        .filter(|base| ranges.iter().all(|(other, _)| commit(other) == Some(*base)));
    let parents = parent_map(
        cwd,
        heads.into_iter().map(String::as_str),
        boundary.map(String::as_str),
    );
    for range in ranges {
        let (base, head) = range;
        match (commit(base), commit(head), tree(base), tree(head), &parents) {
            (Some(base_id), Some(head_id), Some(base_tree), Some(head_tree), Some(parents))
                if reaches(parents, head_id, base_id) =>
            {
                batched.push((range, base_tree.clone(), head_tree.clone()));
            }
            _ => alone.push(range),
        }
    }
    if !batched.is_empty() {
        let input: String = batched
            .iter()
            .map(|(_, base, head)| format!("{base} {head}\n"))
            .collect();
        let output = rename_detection(cwd).and_then(|renames| {
            let args = ["diff-tree", "--stdin", "-r", "--name-only", renames];
            git_piped(cwd, &args, input.as_bytes()).ok()
        });
        if let Some(output) = output {
            let text = String::from_utf8_lossy(&output);
            let headers: std::collections::HashSet<String> = batched
                .iter()
                .map(|(_, base, head)| format!("{base} {head}"))
                .collect();
            let mut lines = text.lines().peekable();
            let mut parsed = Vec::new();
            for (range, base, head) in &batched {
                let header = format!("{base} {head}");
                if lines.next_if(|line| *line == header).is_none() {
                    break;
                }
                let mut paths = Vec::new();
                while let Some(line) = lines.next_if(|line| !headers.contains(*line)) {
                    let line = line.trim();
                    if !line.is_empty() {
                        paths.push(line.to_string());
                    }
                }
                parsed.push(((*range).clone(), paths));
            }
            // A filename can have the exact spelling of a tree-pair
            // header. Accept only an unambiguous, complete sequence.
            if parsed.len() == batched.len() && lines.next().is_none() {
                answers.extend(parsed);
            }
        }
        alone.extend(
            batched
                .iter()
                .map(|(range, _, _)| *range)
                .filter(|range| !answers.contains_key(*range)),
        );
    }
    for range in alone {
        if let Ok(paths) = changed_paths(cwd, &range.0, &range.1) {
            answers.insert(range.clone(), paths);
        }
    }
    answers
}

/// The rename detection `git diff` applies by default, as `diff.renames`
/// sets it, for a plumbing diff that applies none of its own. Unknown
/// settings require the individual command, which may reject them.
pub(super) fn rename_detection(cwd: &Path) -> Option<&'static str> {
    let setting = answers::optional_text(cwd, &["diff_renames"], true, || {
        Ok(git(
            cwd,
            &["config", "--default", "true", "--get", "diff.renames"],
        )
        .ok())
    })
    .ok()??;
    match setting.to_ascii_lowercase().as_str() {
        "false" | "no" | "off" | "0" => Some("--no-renames"),
        "true" | "yes" | "on" | "1" => Some("-M"),
        "copy" | "copies" => Some("-C"),
        _ => None,
    }
}

/// Each commit the `heads` reach, with its parents, from one
/// `rev-list --parents`; `None` when Git could not list them.
pub(super) fn parent_map<'a>(
    cwd: &Path,
    heads: impl Iterator<Item = &'a str>,
    boundary: Option<&str>,
) -> Option<std::collections::HashMap<String, Vec<String>>> {
    let mut input: String = heads.map(|head| format!("{head}\n")).collect();
    if input.is_empty() {
        return Some(Default::default());
    }
    if let Some(base) = boundary {
        input.push_str(&format!("^{base}\n"));
    }
    let listed = git_piped(cwd, &["rev-list", "--parents", "--stdin"], input.as_bytes()).ok()?;
    Some(
        String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let mut ids = line.split_whitespace().map(str::to_string);
                Some((ids.next()?, ids.collect()))
            })
            .collect(),
    )
}

/// Whether `ancestor` is `from` or reachable from it through `parents`.
pub(super) fn reaches(
    parents: &std::collections::HashMap<String, Vec<String>>,
    from: &str,
    ancestor: &str,
) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![from];
    while let Some(commit) = pending.pop() {
        if commit == ancestor {
            return true;
        }
        if seen.insert(commit) {
            pending.extend(
                parents
                    .get(commit)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
    }
    false
}

/// Run the calling test in a child harness. Only that process may enable
/// sharing, which lasts for the lifetime of the process.
#[cfg(test)]
pub(super) fn shared_read_child() -> bool {
    const CHILD: &str = "ARC_TEST_CHILD_SHARED_READS";
    if crate::harness_entry::in_child_mode(CHILD) {
        crate::store::share_reads();
        return true;
    }
    let (switch, token) = crate::harness_entry::child_switch(CHILD);
    let test = std::thread::current();
    let output = crate::child_command::command(std::env::current_exe().unwrap())
        .env(switch, token)
        .args(["--exact", test.name().unwrap(), "--nocapture"])
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored"),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
