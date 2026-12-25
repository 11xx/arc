use super::*;

/// One project's complete change observation: every open change classified
/// into its predicate buckets, with debt and outstanding deferrals, read from
/// the project's own checkout. The workspace inbox and the backlog's
/// per-project block both answer from this one derivation.
pub(super) fn observe_changes(
    ctx: &Ctx,
    store: &Store,
    anchor: &Path,
) -> Result<crate::inbox::Inbox> {
    let project_ctx = ctx.with_cwd(anchor.to_path_buf());
    super::super::messaging::collect_inbox(&project_ctx, store, None)
}

/// Every ledger this workspace can reach, with its label.
///
/// Two discovery modes, and the configured one always wins. With a `data_root`
/// the stores sit side by side and enumerate directly. Without one they live
/// inside each repository's Git common dir, where the journal registry is what
/// knows they exist at all.
pub(super) fn workspace_stores() -> Result<Vec<(String, Store)>> {
    let cfg = crate::config::load()?;
    match cfg.data_root {
        Some(_) => data_root_stores(),
        None => registry_stores(&cfg),
    }
}

/// Ledgers found through the project registry.
///
/// A project the registry knows but cannot reach contributes no store, and
/// says so: `backlog` reports it in full, and these rollups at least name it
/// rather than letting it disappear. A project whose journal keeps a dead
/// anchor is exactly the case worth hearing about, since its ledger may be
/// perfectly healthy at a path nothing here can find.
pub(super) fn registry_stores(cfg: &crate::config::Config) -> Result<Vec<(String, Store)>> {
    let mut stores = Vec::new();
    for project in crate::registry::projects(cfg)? {
        if project.is_orphan() {
            // Named by its journal directory, not by `label()`: for an orphan
            // that reads the dead anchor's last component, which identifies
            // nothing an operator can act on.
            eprintln!(
                "warning: skipping {}: its project is not at {}; \
                 `arc workspace backlog` reports it, `arc journal rebind` adopts it, \
                 `arc workspace retire` retires it",
                project.journal_dir.display(),
                project
                    .anchor
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "any single resolvable path".into())
            );
            continue;
        }
        let Some(root) = project.ledger.clone() else {
            continue;
        };
        let opened = match project.anchor.as_deref() {
            Some(anchor) => Store::open_at_for(&root, anchor),
            None => Store::open_at(&root),
        };
        match opened {
            Ok(Some(store)) => stores.push((project.label(), store)),
            Ok(None) => {}
            Err(error) => eprintln!("warning: skipping {}: {error:#}", project.label()),
        }
    }
    Ok(stores)
}

/// A `data_root` subdirectory that is an arc store, with its slug label.
pub(super) fn data_root_stores() -> Result<Vec<(String, Store)>> {
    let data_root = crate::config::load()?
        .data_root
        .context("data_root is unset")?;
    let mut stores = Vec::new();
    let entries = std::fs::read_dir(&data_root)
        .with_context(|| format!("cannot read data_root {}", data_root.display()))?;
    let mut names: Vec<_> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let root = data_root.join(&name);
        match Store::open_at(&root) {
            Ok(Some(store)) => stores.push((name, store)),
            Ok(None) => {} // not an arc store — skip silently
            Err(error) => eprintln!("warning: skipping {name}: {error:#}"),
        }
    }
    Ok(stores)
}

#[derive(Serialize)]
pub(super) struct Observation {
    pub(super) started_at: String,
    pub(super) finished_at: String,
    /// How the report was built: projects read one after another in one
    /// pass. Arithmetic agreement between project rows and the summary is
    /// checked over the emitted rows; it cannot establish that the
    /// underlying state did not move mid-read, and this report does not
    /// claim it did.
    pub(super) consistency: &'static str,
}

#[derive(Serialize)]
pub(super) struct BacklogScope {
    pub(super) mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) under: Option<String>,
}

#[derive(Clone)]
pub(super) enum ResolvedWorkspaceScope {
    Global,
    Under(PathBuf),
}

impl ResolvedWorkspaceScope {
    pub(super) fn resolve(scope: WorkspaceScope) -> Result<Self> {
        match scope {
            WorkspaceScope::Global => Ok(Self::Global),
            WorkspaceScope::Under(path) => {
                let path = std::fs::canonicalize(&path).with_context(|| {
                    format!("cannot resolve workspace scope {}", path.display())
                })?;
                ensure!(
                    path.is_dir(),
                    "workspace scope is not a directory: {}",
                    path.display()
                );
                Ok(Self::Under(path))
            }
        }
    }

    pub(super) fn includes(&self, anchor: Option<&Path>) -> bool {
        match self {
            Self::Global => true,
            Self::Under(root) => anchor.is_some_and(|anchor| {
                anchor
                    .canonicalize()
                    .unwrap_or_else(|_| anchor.to_path_buf())
                    .starts_with(root)
            }),
        }
    }

    pub(super) fn view(&self) -> BacklogScope {
        match self {
            Self::Global => BacklogScope {
                mode: "global",
                under: None,
            },
            Self::Under(path) => BacklogScope {
                mode: "under",
                under: Some(path.display().to_string()),
            },
        }
    }

    pub(super) fn text(&self) -> String {
        match self {
            Self::Global => "global".to_string(),
            Self::Under(path) => format!("under {}", path.display()),
        }
    }
}

/// The row of each registered project `observe` selects, keyed by its
/// registry position and built on several threads, largest ledger first so
/// the longest read starts at once.
pub(super) fn observe_rows(
    ctx: &Ctx,
    registered: &[crate::registry::Project],
    observe: impl Fn(&crate::registry::Project) -> bool,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    journal: RowRead,
) -> BTreeMap<usize, ProjectBacklog> {
    let shared_registry = (journal.progress || journal.milestones || journal.series_summary)
        .then(|| super::super::progress::reader::Registry::of_slice(registered));
    // Each project runs its movement probes serially on its own worker.
    // This also bounds individual Git fallbacks across the whole collection.
    let limit = journal.ranges.then_some(4);
    observe_projects(registered, observe, limit, |project, anchor| {
        project_row(
            ctx,
            project,
            anchor,
            cutoff,
            journal,
            shared_registry.as_ref(),
        )
    })
}

/// Observe the largest ledgers first and retain registry order for assembly.
pub(super) fn observe_projects<T: Send>(
    registered: &[crate::registry::Project],
    observe: impl Fn(&crate::registry::Project) -> bool,
    limit: Option<usize>,
    row_of: impl Fn(&crate::registry::Project, &Path) -> T + Sync,
) -> BTreeMap<usize, T> {
    let changes = |project: &crate::registry::Project| {
        project.ledger.as_deref().map_or(0, |root| {
            std::fs::read_dir(root.join("changes")).map_or(0, |entries| entries.count())
        })
    };
    let mut selected: Vec<(usize, &crate::registry::Project, &Path)> = registered
        .iter()
        .enumerate()
        .filter(|(_, project)| observe(project))
        .filter_map(|(index, project)| Some((index, project, project.anchor.as_deref()?)))
        .collect();
    selected.sort_by_cached_key(|(_, project, _)| std::cmp::Reverse(changes(project)));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let rows = std::sync::Mutex::new(BTreeMap::new());
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .min(selected.len())
        .min(limit.unwrap_or(usize::MAX));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some((index, project, anchor)) =
                    selected.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let row = row_of(project, anchor);
                    rows.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(*index, row);
                }
            });
        }
    });
    rows.into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
