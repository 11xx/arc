use super::*;

/// Default preview cap on live `questions awaiting settlement` in non-`--all` catchup.
pub(super) const CATCHUP_QUESTIONS_PREVIEW_LIMIT: usize = 5;

/// Maximum bytes read from the newest conclusion or unconsumed handoff when
/// detecting cited open journal filenames for queue preview ranking.
pub(super) const MAX_CITATION_SCAN_BYTES: u64 = 512 * 1024;

/// The journal half of `arc catchup`: live lanes, shared memories, and the
/// actionable queue (full in JSON and `--all`, compact preview in default text).
/// Rendered beside ledger state so one command answers "what is waiting on this
/// project" from both stores at once.
#[derive(Serialize)]
pub(crate) struct Orientation {
    /// Standing references, listed first: what this project keeps coming
    /// back to, kept out of the queue below.
    pins: Vec<pins::PinRow>,
    lanes: Vec<LaneEntry>,
    /// Open workbenches: working material in progress, beside the lanes.
    workbenches: Vec<workbench::WorkbenchRow>,
    memories: Vec<ArtifactEntry>,
    global_memories: Vec<ArtifactEntry>,
    global_memory_error: Option<String>,
    project_journal_error: Option<String>,
    /// Questions no agent may settle. Reported first, because a session that
    /// picks up work while one waits can do everything except the thing that
    /// is actually blocked.
    open_questions: Vec<OpenQuestion>,
    #[serde(flatten)]
    queue: OpenItems,
    /// Open artifact filenames explicitly cited in the newest conclusion or
    /// newest unconsumed handoff, used to boost them in default queue previews.
    #[serde(skip)]
    cited_by_latest: BTreeSet<String>,
}

pub(super) fn read_text_bounded_nofollow(path: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let file = open_read_nofollow(path).ok()?;
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

pub(super) fn collect_cited_open_files(dir: &Path, open: &[ArtifactEntry]) -> BTreeSet<String> {
    if open.is_empty() || !dir.is_dir() {
        return BTreeSet::new();
    }
    let newest_handoff = open
        .iter()
        .find(|entry| entry.kind.as_deref() == Some(JournalKind::Handoff.as_str()))
        .map(|entry| entry.file.as_str());
    let newest_conclusion = sorted_artifact_names(dir).ok().and_then(|names| {
        names.into_iter().find(|name| {
            parse_artifact_name(name)
                .is_some_and(|(_, _, kind)| kind == JournalKind::Conclusion.as_str())
        })
    });

    let mut bodies: Vec<(&str, String)> = Vec::new();
    if let Some(handoff) = newest_handoff {
        if let Some(body) = read_text_bounded_nofollow(&dir.join(handoff), MAX_CITATION_SCAN_BYTES)
        {
            bodies.push((handoff, body));
        }
    }
    if let Some(conclusion) = newest_conclusion.as_deref() {
        if let Some(body) =
            read_text_bounded_nofollow(&dir.join(conclusion), MAX_CITATION_SCAN_BYTES)
        {
            bodies.push((conclusion, body));
        }
    }
    if bodies.is_empty() {
        return BTreeSet::new();
    }

    let mut cited = BTreeSet::new();
    for entry in open {
        let matched = bodies
            .iter()
            .any(|(source, body)| *source != entry.file.as_str() && body.contains(&entry.file));
        if matched {
            cited.insert(entry.file.clone());
        }
    }
    cited
}

pub(super) fn rank_queue_preview_entries<'a>(
    open: &'a [ArtifactEntry],
    current_thread_files: Option<&BTreeSet<String>>,
    cited_by_latest: &BTreeSet<String>,
) -> Vec<&'a ArtifactEntry> {
    let mut ranked: Vec<(u8, usize, &'a ArtifactEntry)> = open
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let is_thread = current_thread_files.is_some_and(|set| set.contains(&entry.file));
            let is_handoff = entry.kind.as_deref() == Some(JournalKind::Handoff.as_str());
            let tier = if is_thread && is_handoff {
                0
            } else if is_thread {
                1
            } else if cited_by_latest.contains(&entry.file) {
                2
            } else {
                3
            };
            (tier, idx, entry)
        })
        .collect();
    ranked.sort_by_key(|(tier, idx, _)| (*tier, *idx));
    ranked.into_iter().map(|(_, _, entry)| entry).collect()
}

pub(crate) fn orientation_with_states(
    ctx: &Ctx,
    shared_states: Option<SharedStatesHint<'_>>,
) -> Result<Orientation> {
    let now = Utc::now();
    let (global_memories, global_memory_error) = match global_memories() {
        Ok(memories) => (memories, None),
        Err(error) => {
            let source = config::global_journal_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|_| "global journal".to_string());
            (Vec::new(), Some(format!("{source}: {error:#}")))
        }
    };
    let project = (|| -> Result<_> {
        let resolution = resolve(&ctx.cwd)?;
        let dir = resolution.directory;
        let project = resolution.anchor.unwrap_or_else(|| ctx.cwd.clone());
        ensure_exchange_settled(&dir)?;
        if let Ok(root) = Store::resolve_root(&project) {
            if let Ok(Some(store)) = Store::open_at_for(&root, &project) {
                if let Some(cached) = projection_cache::read(&store, &dir) {
                    if let Some(pins) = cached
                        .pins
                        .iter()
                        .cloned()
                        .map(pins::CachedPinRow::into_row)
                        .collect::<Option<Vec<_>>>()
                    {
                        let lanes = projection_cache::CachedActiveLane::materialize(
                            &cached.active_lanes,
                            now,
                        );
                        let memories = cached
                            .memories
                            .iter()
                            .cloned()
                            .map(projection_cache::CachedMemoryEntry::into_entry)
                            .collect();
                        let questions = if !cached.questions_with_disposition.is_empty() {
                            cached
                                .questions_with_disposition
                                .iter()
                                .filter(|row| row.disposition == QuestionDisposition::Open)
                                .map(|row| row.question.clone())
                                .collect()
                        } else {
                            cached.open_questions.clone()
                        };
                        let queue =
                            open_items_from_cached(ctx, &dir, &project, None, true, now, &cached);
                        let cited = collect_cited_open_files(&dir, &queue.open);
                        return Ok((pins, lanes, memories, questions, queue, cited));
                    }
                }
            }
        }
        let queue =
            collect_open_in_with_states(ctx, &dir, &project, None, true, shared_states, false)?;
        let events = read_events(&dir)?;
        let cited = collect_cited_open_files(&dir, &queue.open);
        Ok((
            pins::pin_rows_from(&dir, &events)?,
            lanes_from_journal(&events, now),
            live_memories_from(&dir, &events)?,
            questions_from(&dir, &events, false)?,
            queue,
            cited,
        ))
    })();
    let (
        pins,
        lanes,
        workbenches,
        memories,
        open_questions,
        queue,
        cited_by_latest,
        project_journal_error,
    ) = match project {
        Ok((pins, lanes, memories, questions, mut queue, cited)) => {
            let workbenches = std::mem::take(&mut queue.workbenches);
            (
                pins,
                lanes,
                workbenches,
                memories,
                questions,
                queue,
                cited,
                None,
            )
        }
        Err(error) => {
            let source = resolve_dir(&ctx.cwd)
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|_| "project journal".to_string());
            let queue = OpenItems {
                dir: source.clone(),
                open: Vec::new(),
                later: Vec::new(),
                feature_requests: Vec::new(),
                feedback: Vec::new(),
                pending: Vec::new(),
                questions: Vec::new(),
                workbenches: Vec::new(),
            };
            (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                queue,
                BTreeSet::new(),
                Some(format!("{source}: {error:#}")),
            )
        }
    };
    Ok(Orientation {
        pins,
        lanes,
        workbenches,
        memories,
        global_memories,
        global_memory_error,
        project_journal_error,
        open_questions,
        queue,
        cited_by_latest,
    })
}

pub(super) fn memory_preview(
    memories: &[ArtifactEntry],
    compact: bool,
    render: fn(&[ArtifactEntry]),
) {
    let shown = if compact {
        memories.len().min(2)
    } else {
        memories.len()
    };
    render(&memories[..shown]);
    if shown < memories.len() {
        println!("  (+{} more: arc catchup --all)", memories.len() - shown);
    }
}

impl Orientation {
    pub(crate) fn open_entries(&self) -> &[ArtifactEntry] {
        &self.queue.open
    }

    pub(crate) fn render_with_thread(
        &self,
        queue_preview_limit: Option<usize>,
        current_thread_files: Option<&BTreeSet<String>>,
    ) {
        if let Some(error) = &self.project_journal_error {
            println!(
                "journal: unavailable ({})",
                error.replace(['\n', '\r'], " ")
            );
        } else {
            self.render_project(queue_preview_limit, current_thread_files);
            return;
        }
        self.render_global(queue_preview_limit.is_some());
    }

    fn render_global(&self, compact: bool) {
        if let Some(error) = &self.global_memory_error {
            println!(
                "global memory: unavailable ({})",
                error.replace(['\n', '\r'], " ")
            );
        } else {
            memory_preview(&self.global_memories, compact, render_global_memories);
        }
    }

    fn render_project(
        &self,
        queue_preview_limit: Option<usize>,
        current_thread_files: Option<&BTreeSet<String>>,
    ) {
        let compact = queue_preview_limit.is_some();
        if !self.pins.is_empty() {
            pins::render_pins(&self.pins, Utc::now());
        }
        render_lanes(&self.lanes, Utc::now());
        workbench::render_catchup(&self.workbenches, compact);
        if !self.open_questions.is_empty() {
            println!(
                "questions awaiting settlement ({}):",
                self.open_questions.len()
            );
            let shown_questions = if compact {
                self.open_questions
                    .len()
                    .min(CATCHUP_QUESTIONS_PREVIEW_LIMIT)
            } else {
                self.open_questions.len()
            };
            for question in self.open_questions.iter().take(shown_questions) {
                let settle_by = match &question.settle_by {
                    None => "person",
                    Some(value) => value.as_str(),
                };
                if settle_by == "person" {
                    println!(
                        "  {}  {}  {}",
                        question.question,
                        question.topic,
                        question.heading.as_deref().unwrap_or("")
                    );
                } else {
                    println!(
                        "  {}  {}  {}  (settle by: {settle_by})",
                        question.question,
                        question.topic,
                        question.heading.as_deref().unwrap_or("")
                    );
                }
            }
            let omitted_questions = self.open_questions.len().saturating_sub(shown_questions);
            if omitted_questions > 0 {
                println!("  (+{omitted_questions} more: arc journal questions)");
            }
            println!("  `arc journal questions` for the options, `journal answer` to settle one");
        }
        memory_preview(&self.memories, compact, render_memories);
        self.render_global(compact);
        match queue_preview_limit {
            Some(cap) => self.render_queue_preview(cap, current_thread_files),
            None => self.render_queue_full(),
        }
    }

    fn render_queue_preview(&self, cap: usize, current_thread_files: Option<&BTreeSet<String>>) {
        let (open, later, feature_requests) = self.queue.tier_counts();
        let feedback = self.queue.feedback.len();
        let pending = self.queue.pending.len();
        println!("journal: {}", self.queue.dir());
        if open == 0 && later == 0 && feature_requests == 0 && feedback == 0 && pending == 0 {
            println!("  (none)");
            return;
        }
        let mut counts = format!("{open} open, {later} later, {feature_requests} feature-request");
        if feedback > 0 {
            counts.push_str(&format!(", {feedback} feedback"));
        }
        if pending > 0 {
            counts.push_str(&format!(", {pending} pending transition"));
        }
        println!("  {counts}");
        let ordered = rank_queue_preview_entries(
            &self.queue.open,
            current_thread_files,
            &self.cited_by_latest,
        );
        let shown = ordered.len().min(cap);
        for entry in ordered.into_iter().take(shown) {
            let kind = entry.kind.as_deref().unwrap_or("");
            let heading = entry.heading.as_deref().unwrap_or(entry.topic.as_str());
            let hint = render_plan_closure_hint(entry);
            let is_thread = current_thread_files.is_some_and(|set| set.contains(&entry.file));
            let thread_mark = if is_thread { " [this thread]" } else { "" };
            let cited_mark = if !is_thread && self.cited_by_latest.contains(&entry.file) {
                " [cited]"
            } else {
                ""
            };
            let age_mark = entry
                .age_seconds
                .map(|seconds| format!(" ({}d)", seconds / 86_400))
                .unwrap_or_default();
            println!(
                "  {}  {kind}  {heading}{hint}{thread_mark}{cited_mark}{age_mark}",
                entry.file
            );
        }
        let omitted = open.saturating_sub(shown);
        if omitted > 0 {
            println!("  (+{omitted} more open)");
        }
        println!("  full queue: arc journal open");
    }

    fn render_queue_full(&self) {
        println!("journal: {}", self.queue.dir());
        println!("  {OPEN_TIER_LEGEND}");
        for (label, entries) in [
            ("open", &self.queue.open),
            ("later", &self.queue.later),
            ("feature-request", &self.queue.feature_requests),
            ("feedback", &self.queue.feedback),
            ("pending transition", &self.queue.pending),
        ] {
            println!("{label} ({}):", entries.len());
            if entries.is_empty() {
                println!("  (none)");
            }
            for entry in entries {
                render_open_entry(entry);
            }
        }
    }
}
