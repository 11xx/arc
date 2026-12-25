//! Opt-in Git hook pack and commit↔change linkage. arc never installs hooks
//! silently: `hooks install` is an explicit action, hook scripts are marked so
//! `uninstall` only removes arc's own, and every hook probes for `arc` on PATH
//! before running it and unconditionally exits 0 so it can never block a commit.

use super::*;

/// Marker line identifying an arc-authored hook script.
const MARKER: &str = "# arc-managed hook";
const HOOKS: [&str; 2] = ["post-commit", "prepare-commit-msg"];

fn hook_script(name: &str) -> String {
    format!(
        "#!/bin/sh\n{MARKER}\ncommand -v arc >/dev/null 2>&1 || exit 0\narc hook-run {name} \"$@\"\nexit 0\n"
    )
}

fn is_arc_hook(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|text| text.contains(MARKER))
        .unwrap_or(false)
}

pub fn install(ctx: &Ctx, force: bool) -> Result<()> {
    let dir = gitio::git_path(&ctx.cwd, "hooks")?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create hooks dir {}", dir.display()))?;
    for name in HOOKS {
        let path = dir.join(name);
        if path.exists() && !is_arc_hook(&path) {
            if !force {
                bail!(
                    "{name} hook already exists and is not arc-managed; \
                     rerun with --force to replace it (the current hook is saved as {name}.pre-arc)"
                );
            }
            let saved = dir.join(format!("{name}.pre-arc"));
            std::fs::rename(&path, &saved)
                .with_context(|| format!("cannot save existing hook to {}", saved.display()))?;
            println!("saved existing {name} to {name}.pre-arc");
        }
        std::fs::write(&path, hook_script(name))
            .with_context(|| format!("cannot write {}", path.display()))?;
        make_executable(&path)?;
        println!("installed: {name}");
    }
    Ok(())
}

pub fn uninstall(ctx: &Ctx) -> Result<()> {
    let dir = gitio::git_path(&ctx.cwd, "hooks")?;
    for name in HOOKS {
        let path = dir.join(name);
        if path.exists() && is_arc_hook(&path) {
            std::fs::remove_file(&path)
                .with_context(|| format!("cannot remove {}", path.display()))?;
            println!("removed: {name}");
        }
    }
    Ok(())
}

pub fn status(ctx: &Ctx) -> Result<()> {
    let dir = gitio::git_path(&ctx.cwd, "hooks")?;
    for name in HOOKS {
        let path = dir.join(name);
        let state = if !path.exists() {
            "absent"
        } else if is_arc_hook(&path) {
            "arc-managed"
        } else {
            "foreign"
        };
        println!("{name}: {state}");
    }
    Ok(())
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)
        .with_context(|| format!("cannot chmod {}", path.display()))
}

/// Dispatch a hook. Hooks are advisory and must never block a commit, so any
/// internal failure is swallowed and the process still exits 0.
pub fn hook_run(ctx: &Ctx, name: &str, args: &[String]) -> i32 {
    let result = match name {
        "post-commit" => post_commit(ctx),
        "prepare-commit-msg" => prepare_commit_msg(ctx, args),
        _ => Ok(()),
    };
    if let Err(error) = result {
        eprintln!("arc hook {name}: {error:#}");
    }
    0
}

/// The open change whose branch is currently checked out, if any; falls back
/// to a closed change on the branch so post-commit can warn about it.
/// Unreadable changes are logged and skipped so one corrupt change cannot break
/// hooks for healthy branches.
fn change_for_branch(ctx: &Ctx, store: &Store) -> Result<Option<ChangeState>> {
    let Some(branch) = gitio::current_branch(&ctx.cwd)? else {
        return Ok(None);
    };
    let mut closed_match = None;
    let read = store.read()?;
    for change_id in read.change_ids()? {
        let state = match read.state(&change_id) {
            Ok(state) => state,
            Err(error) => {
                eprintln!("warning: unreadable change {change_id}: {error:#}");
                continue;
            }
        };
        if state.branch != branch {
            continue;
        }
        if state.is_closed() {
            closed_match = Some(state);
        } else {
            return Ok(Some(state));
        }
    }
    Ok(closed_match)
}

fn post_commit(ctx: &Ctx) -> Result<()> {
    let store = ctx.store()?;
    let Some(state) = change_for_branch(ctx, &store)? else {
        return Ok(());
    };
    if state.is_closed() {
        println!(
            "arc: this branch's change {} is closed; new commits are not tracked",
            state.change_id
        );
        return Ok(());
    }
    // A new commit moves the head past any approved snapshot, so an approval
    // bound to that exact head no longer holds.
    let head = gitio::branch_head(&ctx.cwd, &state.branch)?;
    if let Some(verdict) = state.latest_verdict() {
        if verdict.verdict == Verdict::Approved {
            if let Some(patchset) = state
                .patchsets
                .iter()
                .find(|patchset| patchset.id == verdict.patchset_id)
            {
                if patchset.approved_head != head {
                    let short: String = patchset.approved_head.chars().take(12).collect();
                    println!(
                        "arc: approval on {} is now stale ({} approved at {short})",
                        state.change_id, patchset.id
                    );
                }
            }
        }
    }
    Ok(())
}

/// Git passes `$2` as the commit message source to `prepare-commit-msg`:
/// `"merge"`, `"squash"`, and `"commit"` (`-c`/`-C`/`--amend`) carry existing
/// or synthetic commit messages that must not be rewritten by the hook, while
/// interactive commits (absent/`""`), `"template"`, and `"message"` (`-m`/`-F`)
/// receive the branch's `Arc-Change` trailer.
fn should_skip_commit_source(source: Option<&str>) -> bool {
    matches!(source, Some("merge" | "squash" | "commit"))
}

/// What starts a comment line in the message Git is preparing, or `None` when
/// every line is content.
///
/// Git runs the hook with `GIT_EDITOR=:` when no editor opens, and it keeps
/// `#` lines of such a message, so a subject like `#123 Fix parser` is text.
fn comment_prefix(cwd: &Path, git_editor: Option<&str>, body: &str) -> Option<String> {
    if git_editor == Some(":") {
        return None;
    }
    // The two keys name one setting, so Git takes whichever it read last.
    let configured = gitio::git(
        cwd,
        &["config", "--get-regexp", r"^core\.comment(char|string)$"],
    )
    .ok()
    .and_then(|listed| {
        let (_, value) = listed.lines().last()?.split_once(' ')?;
        Some(value.trim().to_string())
    })
    .filter(|value| !value.is_empty());
    match configured {
        Some(value) if value != "auto" => Some(value),
        Some(_) => Some(automatic_comment_prefix(body)),
        None => Some("#".to_string()),
    }
}

/// The character Git chose under `core.commentChar = auto`: the one its
/// scissors line, or otherwise its closing comment block, starts with.
fn automatic_comment_prefix(body: &str) -> String {
    let candidate = |line: &str| {
        line.chars()
            .next()
            .filter(|first| "#;@!$%^&|:".contains(*first))
            .map(String::from)
    };
    body.lines()
        .find_map(|line| candidate(line).filter(|prefix| is_scissors_line(line, prefix)))
        .or_else(|| {
            body.lines()
                .rfind(|line| !line.trim().is_empty())
                .and_then(candidate)
        })
        .unwrap_or_else(|| "#".to_string())
}

fn is_scissors_line(line: &str, comment: &str) -> bool {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let Some(rest) = trimmed.strip_prefix(comment) else {
        return false;
    };
    let Some((left, right)) = rest.split_once(">8") else {
        return false;
    };
    let is_dashes = |part: &str| {
        let mut dashes = 0usize;
        for ch in part.chars() {
            if ch == '-' {
                dashes += 1;
            } else if !ch.is_ascii_whitespace() {
                return false;
            }
        }
        dashes >= 4
    };
    is_dashes(left) && is_dashes(right)
}

/// Insert `trailer` into a `COMMIT_EDITMSG` body above Git's trailing comment
/// block and `# ------------------------ >8 ------------------------` scissors
/// line, using the canonical trailer block layout. `comment` is what starts a
/// comment line; without one the whole body is content.
fn insert_commit_msg_trailer(body: &str, trailer: &str, comment: Option<&str>) -> String {
    let is_comment = |text: &str| comment.is_some_and(|prefix| text.starts_with(prefix));
    let mut lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut offset = 0usize;
    for segment in body.split_inclusive('\n') {
        let end = offset + segment.len();
        lines.push((offset, end, segment));
        offset = end;
    }

    let scissors_idx = lines
        .iter()
        .position(|&(_, _, text)| comment.is_some_and(|prefix| is_scissors_line(text, prefix)));
    let before_scissors_lines = match scissors_idx {
        Some(idx) => &lines[..idx],
        None => &lines[..],
    };
    let scissors_offset = scissors_idx
        .map(|idx| lines[idx].0)
        .unwrap_or_else(|| body.len());

    if before_scissors_lines
        .iter()
        .any(|&(_, _, text)| !is_comment(text) && text.trim() == trailer)
    {
        return body.to_string();
    }

    let last_content_idx = before_scissors_lines
        .iter()
        .rposition(|&(_, _, text)| !text.trim().is_empty() && !is_comment(text));

    match last_content_idx {
        Some(content_idx) => {
            let editable_end = before_scissors_lines[content_idx].1;
            let first_trailing_comment_offset = before_scissors_lines[content_idx + 1..]
                .iter()
                .find(|&&(_, _, text)| is_comment(text))
                .map(|&(start, _, _)| start)
                .unwrap_or(scissors_offset);
            let tail = &body[first_trailing_comment_offset..];
            let mut edited = String::from_utf8_lossy(&crate::trailers::edit(
                &body.as_bytes()[..editable_end],
                &[],
                &[trailer.to_string()],
            ))
            .into_owned();
            if !edited.ends_with('\n') {
                edited.push('\n');
            }
            edited.push_str(tail);
            edited
        }
        None => {
            let first_comment_offset = before_scissors_lines
                .iter()
                .find(|&&(_, _, text)| is_comment(text))
                .map(|&(start, _, _)| start)
                .unwrap_or(scissors_offset);
            let tail = &body[first_comment_offset..];
            format!("\n\n{trailer}\n{tail}")
        }
    }
}

fn prepare_commit_msg(ctx: &Ctx, args: &[String]) -> Result<()> {
    let Some(path) = args.first() else {
        return Ok(());
    };
    let source = args.get(1).map(String::as_str);
    if should_skip_commit_source(source) {
        return Ok(());
    }
    let store = ctx.store()?;
    let Some(state) = change_for_branch(ctx, &store)? else {
        return Ok(());
    };
    if state.is_closed() {
        return Ok(());
    }
    let Ok(body) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let trailer = format!("Arc-Change: {}", state.change_id);
    let git_editor = std::env::var("GIT_EDITOR").ok();
    let comment = comment_prefix(&ctx.cwd, git_editor.as_deref(), &body);
    let updated = insert_commit_msg_trailer(&body, &trailer, comment.as_deref());
    if updated == body {
        return Ok(());
    }
    std::fs::write(path, updated).with_context(|| format!("cannot write {path}"))?;
    Ok(())
}

/// Changes whose recorded revisions match a commit (unique-prefix accepted):
/// any patchset head, or the integration/closure commit. Ledger-only — no
/// commit-trailer scanning. A change whose state cannot be read is named on
/// stderr, and the answer says it might also record the commit.
pub fn query_commit(ctx: &Ctx, sha: &str, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let mut matched = Vec::new();
    let mut unreadable = Vec::new();
    let mut states = std::collections::BTreeMap::new();
    let read = store.read()?;
    for change_id in read.change_ids()? {
        let state = match read.state(&change_id) {
            Ok(state) => state,
            Err(error) => {
                eprintln!("warning: unreadable change {change_id}: {error:#}");
                unreadable.push(change_id);
                continue;
            }
        };
        let mut revisions: Vec<&str> = state
            .patchsets
            .iter()
            .map(|patchset| patchset.head.as_str())
            .collect();
        if let Some(closure) = &state.closure {
            if let Some(commit) = &closure.integrated_commit {
                revisions.push(commit);
            }
        }
        if revisions.iter().any(|rev| rev.starts_with(sha)) {
            matched.push(state.clone());
        }
        states.insert(change_id, state);
    }
    let found = !matched.is_empty();
    if json {
        let rows: Vec<serde_json::Value> = matched
            .iter()
            .map(|state| super::lifecycle::list_row(state, &states))
            .collect();
        for change_id in &unreadable {
            eprintln!("warning: unreadable change {change_id} might also record the commit");
        }
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    for state in matched {
        println!(
            "{}  [{}] {}",
            state.change_id,
            change_status(&state),
            state.title
        );
    }
    if !unreadable.is_empty() {
        let unreadable = unreadable.join(", ");
        if found {
            println!("this match may not be unique: unreadable changes might also record the commit: {unreadable}");
        } else {
            println!(
                "no readable change records this commit; unreadable changes might: {unreadable}"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_source_skips_merge_squash_and_commit_but_keeps_interactive_template_and_message() {
        assert!(should_skip_commit_source(Some("merge")));
        assert!(should_skip_commit_source(Some("squash")));
        assert!(should_skip_commit_source(Some("commit")));
        assert!(!should_skip_commit_source(None));
        assert!(!should_skip_commit_source(Some("")));
        assert!(!should_skip_commit_source(Some("message")));
        assert!(!should_skip_commit_source(Some("template")));
    }

    #[test]
    fn insert_commit_msg_trailer_places_trailer_above_comments_and_scissors() {
        let trailer = "Arc-Change: chg-123";

        // 1. Plain `git commit -m` subject gets separated by a blank line.
        assert_eq!(
            insert_commit_msg_trailer("feat: work\n", trailer, Some("#")),
            "feat: work\n\nArc-Change: chg-123\n"
        );

        // 2. Existing trailer block gains the trailer in the same block.
        assert_eq!(
            insert_commit_msg_trailer(
                "feat: work\n\nSigned-off-by: Alice <a@b.com>\n",
                trailer,
                Some("#")
            ),
            "feat: work\n\nSigned-off-by: Alice <a@b.com>\nArc-Change: chg-123\n"
        );

        // 3. Interactive `git commit -v` message with `#` comments and scissors.
        let verbose = "\n# Please enter the commit message for your changes.\n\
# ------------------------ >8 ------------------------\n\
# Do not modify or remove the line above.\n\
diff --git a/a.rs b/a.rs\n\
+Arc-Change: chg-123\n";
        let out_verbose = insert_commit_msg_trailer(verbose, trailer, Some("#"));
        let trailer_pos = out_verbose.find("Arc-Change: chg-123").unwrap();
        let comment_pos = out_verbose.find("# Please enter").unwrap();
        let scissors_pos = out_verbose
            .find("# ------------------------ >8 ------------------------")
            .unwrap();
        assert!(trailer_pos < comment_pos, "{out_verbose}");
        assert!(comment_pos < scissors_pos, "{out_verbose}");

        // 4. Subject followed by `#` comments and scissors keeps trailer above both.
        let with_subject_and_scissors = "feat: work\n\n# On branch arc/feat\n\
# ------------------------ >8 ------------------------\n\
diff --git a/a.rs b/a.rs\n";
        assert_eq!(
            insert_commit_msg_trailer(with_subject_and_scissors, trailer, Some("#")),
            "feat: work\n\nArc-Change: chg-123\n# On branch arc/feat\n\
# ------------------------ >8 ------------------------\n\
diff --git a/a.rs b/a.rs\n"
        );

        // 5. Already present above scissors is idempotent.
        let already = "feat: work\n\nArc-Change: chg-123\n# On branch arc/feat\n";
        assert_eq!(
            insert_commit_msg_trailer(already, trailer, Some("#")),
            already
        );

        // 6. Comment inside body followed by text and scissors places trailer after body text.
        let inline_comment = "feat: work\n# note\nmore body\n\
# ------------------------ >8 ------------------------\n\
diff --git a/a.rs b/a.rs\n";
        assert_eq!(
            insert_commit_msg_trailer(inline_comment, trailer, Some("#")),
            "feat: work\n# note\nmore body\n\nArc-Change: chg-123\n\
# ------------------------ >8 ------------------------\n\
diff --git a/a.rs b/a.rs\n"
        );
    }

    #[test]
    fn hash_lines_are_content_when_git_opens_no_editor() {
        let dir = tempfile::tempdir().unwrap();
        gitio::git(dir.path(), &["init", "-q"]).unwrap();
        let trailer = "Arc-Change: chg-123";
        let body = "#123 Fix parser\n";
        assert_eq!(comment_prefix(dir.path(), Some(":"), body), None);
        assert_eq!(
            insert_commit_msg_trailer(body, trailer, None),
            "#123 Fix parser\n\nArc-Change: chg-123\n"
        );
    }

    #[test]
    fn a_configured_comment_marker_bounds_the_editable_message() {
        let dir = tempfile::tempdir().unwrap();
        gitio::git(dir.path(), &["init", "-q"]).unwrap();
        let trailer = "Arc-Change: chg-123";
        let body = "#123 Fix parser\n\n; On branch arc/feat\n\
; ------------------------ >8 ------------------------\n\
diff --git a/a.rs b/a.rs\n";
        let expected = "#123 Fix parser\n\nArc-Change: chg-123\n; On branch arc/feat\n\
; ------------------------ >8 ------------------------\n\
diff --git a/a.rs b/a.rs\n";
        for marker in [";", "auto"] {
            gitio::git(dir.path(), &["config", "core.commentChar", marker]).unwrap();
            let comment = comment_prefix(dir.path(), None, body);
            assert_eq!(comment.as_deref(), Some(";"), "{marker}");
            assert_eq!(
                insert_commit_msg_trailer(body, trailer, comment.as_deref()),
                expected
            );
        }
    }

    #[test]
    fn the_comment_marker_git_reads_last_wins_under_either_name() {
        let dir = tempfile::tempdir().unwrap();
        gitio::git(dir.path(), &["init", "-q"]).unwrap();
        let config = dir.path().join(".git/config");
        let base = std::fs::read_to_string(&config).unwrap();
        for (first, last) in [
            ("commentString", "commentChar"),
            ("commentChar", "commentString"),
        ] {
            std::fs::write(
                &config,
                format!("{base}[core]\n\t{first} = %\n\t{last} = \";\"\n"),
            )
            .unwrap();
            assert_eq!(
                comment_prefix(dir.path(), None, "").as_deref(),
                Some(";"),
                "{last} is read last"
            );
        }
    }
}
