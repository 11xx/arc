//! Validate an identity repair and publish the replacement journal atomically.

use super::*;

/// The identity fields one provenance repair replaces. Absent means the
/// recorded value stays; nothing is inferred for a field nobody named.
#[derive(Clone, Copy)]
pub(super) struct Reattribution<'a> {
    pub(super) actor: Option<&'a str>,
    pub(super) harness: Option<&'a str>,
    pub(super) session: Option<&'a str>,
    pub(super) model: Option<&'a str>,
}

impl Reattribution<'_> {
    fn named(&self) -> Vec<(&'static str, &str)> {
        let mut named = Vec::new();
        if let Some(value) = self.actor {
            named.push(("actor", value));
        }
        if let Some(value) = self.harness {
            named.push(("harness", value));
        }
        if let Some(value) = self.model {
            named.push(("model", value));
        }
        if let Some(value) = self.session {
            named.push(("session", value));
        }
        named
    }
}

/// Repair the recorded authorship of one artifact's creation event, in place.
///
/// This is a maintenance operation, not an ordinary journal write: ordinary
/// mutation appends, while this rewrites exactly one line of `events.jsonl`
/// and leaves every byte of every other record untouched. The whole log is
/// validated before anything is written, the journal transition and event-write
/// locks are held across the read and the replace, the previous bytes are kept as
/// `events.jsonl.bak`, and the replacement is published by fsync and rename,
/// so an interruption leaves either the old file or the fully written one.
///
/// Only the artifact's creation event (`note`) is repairable. Every other
/// event kind records a contribution, a decision, or a claim whose identity
/// review, planner credit, or continuation rests on, so those kinds are
/// refused by name rather than rewritten. An event recording an
/// `on-behalf-of` subject is refused as well: reattributing the invoker of a
/// delegated record without its subject would credit the wrong side.
pub(super) fn reattribute(
    ctx: &Ctx,
    filename: &str,
    event_kind: &str,
    replacement: Reattribution<'_>,
    dry_run: bool,
) -> Result<i32> {
    check_artifact_name(ctx, filename)?;
    if event_kind != "note" {
        bail!(
            "provenance repair covers the artifact creation event (`note`); {event_kind} \
             events record contribution or decisions that provenance repair must not rewrite"
        );
    }
    let named = replacement.named();
    if named.is_empty() {
        bail!("pass at least one of --set-actor, --set-harness, --set-session, --set-model");
    }
    for (field, value) in &named {
        if value.trim().is_empty() {
            bail!("--set-{field} must not be empty; provenance is never cleared by this operation");
        }
        // A repair records a value as fresh as any other write's.
        let session = replacement.session.or(ctx.session.as_deref());
        let reason = match *field {
            "actor" => crate::coordinate::actor_defect(value).map(|defect| defect.reason()),
            "model" => {
                crate::coordinate::model_defect(value, session).map(|defect| defect.reason())
            }
            _ => crate::coordinate::is_placeholder(value)
                .then_some("a placeholder is not a coordinate"),
        };
        if let Some(reason) = reason {
            bail!("--set-{field} {value:?}: {reason}; name the value the record should carry");
        }
    }

    let dir = resolve_dir(&ctx.cwd)?;
    if artifact_body_path(&dir, filename).is_none() {
        return Err(missing_write_target(&dir, filename));
    }
    let _lock = lock_journal_transition(&dir)?;
    let _events = lock_journal_events(&dir)?;
    let path = dir.join("events.jsonl");
    let original =
        std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let text = String::from_utf8(original.clone())
        .with_context(|| format!("{} is not UTF-8", path.display()))?;

    let mut raw: Vec<String> = Vec::new();
    let mut parsed: Vec<Option<JournalEvent>> = Vec::new();
    let mut values: Vec<Option<serde_json::Value>> = Vec::new();
    let mut matches: Vec<usize> = Vec::new();
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let body = line.strip_suffix('\n').unwrap_or(line);
        if body.trim().is_empty() {
            raw.push(line.to_string());
            parsed.push(None);
            values.push(None);
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(body).with_context(|| {
            format!(
                "{} line {} is not JSON; provenance repair writes nothing",
                path.display(),
                index + 1
            )
        })?;
        let event: JournalEvent = serde_json::from_value(value.clone()).with_context(|| {
            format!(
                "{} line {} is not a journal event; provenance repair writes nothing",
                path.display(),
                index + 1
            )
        })?;
        if !event.known() {
            bail!(
                "{} line {} is not an event this build understands (event {:?}); \
                 provenance repair writes nothing",
                path.display(),
                index + 1,
                event.event
            );
        }
        if event.file.as_deref() == Some(filename) && event.event == event_kind {
            matches.push(index);
        }
        raw.push(line.to_string());
        parsed.push(Some(event));
        values.push(Some(value));
    }

    let index = match matches.as_slice() {
        [] => bail!(
            "no {event_kind} creation event names {filename} in {}",
            path.display()
        ),
        [index] => *index,
        many => bail!(
            "{} creation events name {filename} (lines {}); precise repair needs one",
            many.len(),
            many.iter()
                .map(|index| (index + 1).to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let target = parsed[index].as_ref().expect("the target line parsed");
    if target.on_behalf_of.is_some() {
        bail!(
            "the creation event for {filename} records an on-behalf-of subject; \
             provenance repair does not reattribute a delegated contribution"
        );
    }

    if replacement.model.is_some() || replacement.session.is_some() {
        if let Some(model) = replacement.model.or(target.model.as_deref()) {
            let session = replacement.session.or(target.session());
            let session_collision = session.is_some_and(|session| {
                model
                    .split('#')
                    .next()
                    .is_some_and(|model| model.trim() == session.trim())
            });
            if replacement.model.is_some() || session_collision {
                if let Some(defect) = crate::coordinate::model_defect(model, session) {
                    bail!(
                        "--set-model {model:?}: {}; name the value the record should carry",
                        defect.reason()
                    );
                }
            }
        }
    }

    let mut value = values[index].clone().expect("the target line parsed");
    let object = value
        .as_object_mut()
        .expect("a journal event is a JSON object");
    let mut changed: Vec<(&'static str, Option<String>)> = Vec::new();
    for (field, rewritten) in &named {
        let current = object
            .get(*field)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if current.as_deref() == Some(*rewritten) {
            continue;
        }
        object.insert(
            (*field).to_string(),
            serde_json::Value::String((*rewritten).to_string()),
        );
        changed.push((field, current));
    }
    if changed.is_empty() {
        bail!(
            "the {event_kind} event for {filename} already records the requested \
             identity; nothing to repair"
        );
    }
    let session_changed = changed
        .iter()
        .any(|(field, _)| matches!(*field, "harness" | "session"));
    if session_changed {
        object.remove("model_observation");
        object.remove("model_disagreement");
        object.remove("model_source");
        object.remove("model_unavailable");
        object.remove("session_resolution");
        object.remove("session_resolution_reason");
    }
    if changed.iter().any(|(field, _)| *field == "model") {
        object.remove("model_unavailable");
        object.insert("model_source".to_string(), serde_json::json!("flag"));
        let observed = object
            .get("model_observation")
            .and_then(|observation| observation.get("observed"))
            .and_then(serde_json::Value::as_str);
        let declared = object.get("model").and_then(serde_json::Value::as_str);
        let disagreement = match (declared, observed) {
            (Some(declared), Some(observed)) if declared != observed => {
                Some(serde_json::json!({"declared": declared, "observed": observed}))
            }
            _ => None,
        };
        object.remove("model_disagreement");
        if let Some(disagreement) = disagreement {
            object.insert("model_disagreement".to_string(), disagreement);
        }
    }
    let repaired: JournalEvent = serde_json::from_value(value.clone())
        .context("the repaired record would not be a journal event")?;
    if !repaired.known() {
        bail!("the repaired record would not be an event this build understands");
    }

    // A record elsewhere that carries the replaced identity is a reference
    // this repair deliberately does not touch: another artifact's authorship,
    // or a source coordinate naming the recording. Naming them is what makes
    // the remaining work a decision rather than an omission.
    let mut references: Vec<(usize, String)> = Vec::new();
    for (position, candidate) in parsed.iter().enumerate() {
        if position == index {
            continue;
        }
        let Some(candidate) = candidate else {
            continue;
        };
        for (field, previous) in &changed {
            let Some(previous) = previous.as_deref() else {
                continue;
            };
            let records = match *field {
                "actor" => candidate.actor.as_deref() == Some(previous),
                "harness" => candidate.harness() == Some(previous),
                "model" => candidate.model.as_deref() == Some(previous),
                "session" => candidate.session() == Some(previous),
                _ => false,
            };
            if records {
                references.push((position, format!("records {field}={previous}")));
                continue;
            }
            if let Some((harness, session)) =
                candidate.source.as_ref().and_then(SourceRef::recording)
            {
                let sources = (*field == "harness" && harness == previous)
                    || (*field == "session" && session == previous);
                if sources {
                    references.push((position, format!("sources {field}={previous}")));
                }
            }
        }
    }

    println!("artifact: {filename}");
    println!(
        "event: {event_kind} in {} (line {})",
        path.display(),
        index + 1
    );
    for (field, previous) in &changed {
        let rewritten = named
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, value)| *value)
            .unwrap_or_default();
        println!(
            "{field}: {} -> {rewritten}",
            previous.as_deref().unwrap_or("(absent)")
        );
    }
    if !references.is_empty() {
        println!(
            "other records naming the replaced identity ({}):",
            references.len()
        );
        for (position, what) in references.iter().take(20) {
            let kind = parsed[*position]
                .as_ref()
                .map(|event| event.event.as_str())
                .unwrap_or_default();
            println!("  line {}: {kind} {what}", position + 1);
        }
        if references.len() > 20 {
            println!("  … and {} more", references.len() - 20);
        }
    }
    if dry_run {
        println!("dry run: nothing written");
        return Ok(0);
    }

    // Product writers share the event lock. This comparison also detects
    // external edits made before it; tools ignoring the lock cannot be serialized.
    let current =
        std::fs::read(&path).with_context(|| format!("cannot re-read {}", path.display()))?;
    if current != original {
        bail!(
            "{} changed while the repair was prepared; retry",
            path.display()
        );
    }

    let mut rewritten = String::with_capacity(text.len() + 64);
    for (position, line) in raw.iter().enumerate() {
        if position == index {
            rewritten.push_str(&serde_json::to_string(&value)?);
            if line.ends_with('\n') {
                rewritten.push('\n');
            }
        } else {
            rewritten.push_str(line);
        }
    }

    let backup = dir.join(PROVENANCE_BACKUP);
    let staging = dir.join(REPAIR_STAGING_DIR);
    replace_file(&backup, &original, &staging)?;
    replace_file(&path, rewritten.as_bytes(), &staging)?;
    forget_projection(&dir);
    crate::feed::journal_written(&dir);
    println!(
        "repaired: {filename}; previous bytes at {}",
        backup.display()
    );
    Ok(0)
}

/// Durably replace one file's bytes: write a temporary in `staging`, fsync
/// it, rename it over the destination, and fsync the directory. A crash
/// leaves either the previous file or the fully written new one; a temporary
/// left behind sits in a directory no reader scans.
fn replace_file(path: &Path, bytes: &[u8], staging: &Path) -> Result<()> {
    use std::io::Write;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    std::fs::create_dir_all(staging)
        .with_context(|| format!("cannot create {}", staging.display()))?;
    let temporary = staging.join(format!(".{name}.{}.tmp", crate::ids::new_identifier()));
    let publish = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| format!("cannot create {}", temporary.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
            .with_context(|| format!("cannot replace {}", path.display()))?;
        let dir = path
            .parent()
            .context("replacement path has no parent directory")?;
        std::fs::File::open(dir)
            .with_context(|| format!("cannot fsync {}", dir.display()))?
            .sync_all()
            .with_context(|| format!("cannot fsync {}", dir.display()))?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&temporary);
    publish
}
