use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) enum ResolutionSource {
    Global,
    Env,
    ConfigPrefix,
    Git,
    RecordedAnchor,
    SluggedPath,
}

impl ResolutionSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            ResolutionSource::Global => "global",
            ResolutionSource::Env => "env",
            ResolutionSource::ConfigPrefix => "config-prefix",
            ResolutionSource::Git => "git",
            ResolutionSource::RecordedAnchor => "recorded-anchor",
            ResolutionSource::SluggedPath => "slugged-path",
        }
    }
}

pub(super) struct JournalResolution {
    pub(super) directory: PathBuf,
    pub(super) source: ResolutionSource,
    pub(super) anchor: Option<PathBuf>,
    pub(super) relative_config_prefix: bool,
}

/// Resolve the journal directory from an explicit directory, a configured
/// stable path scope, Git repository identity, or a recorded root-journal
/// binding.
pub fn resolve_dir(cwd: &Path) -> Result<PathBuf> {
    Ok(resolve(cwd)?.directory)
}

/// The `dir:` line above a listing of artifact rows. The operator journal's
/// rows read only with `--global`, so its listing says so once.
pub(super) fn print_dir_header(dir: &Path) {
    println!("dir: {}", dir.display());
    if is_global_dir(dir).unwrap_or(false) {
        println!("read with: arc journal show --global <file>");
    }
}

pub(super) fn is_global_dir(path: &Path) -> Result<bool> {
    Ok(config::resolved(path) == config::resolved(&config::global_journal_dir()?))
}

pub(super) fn resolve(cwd: &Path) -> Result<JournalResolution> {
    resolve_with(cwd, JournalSearch::Registered)
}

pub(super) enum JournalSearch {
    Registered,
    Bind,
    Local,
}

pub(super) fn resolve_with(cwd: &Path, search: JournalSearch) -> Result<JournalResolution> {
    if is_global_dir(cwd)? {
        return Ok(JournalResolution {
            directory: config::global_journal_dir()?,
            source: ResolutionSource::Global,
            anchor: None,
            relative_config_prefix: false,
        });
    }
    if let Some(dir) = std::env::var_os("ARC_JOURNAL_DIR") {
        return Ok(JournalResolution {
            directory: anchor_journal_destination(cwd, PathBuf::from(dir))?,
            source: ResolutionSource::Env,
            anchor: None,
            relative_config_prefix: false,
        });
    }
    let cfg = config::load()?;
    let canonical_cwd = std::fs::canonicalize(cwd)
        .with_context(|| format!("cannot canonicalize journal cwd {}", cwd.display()))?;
    // A Git repository is one project even when it has several checkout
    // paths. Match configured journal prefixes against that shared root so a
    // prefix cannot send the primary and a linked worktree to different
    // journals. Non-repository directories retain their cwd-based scopes.
    let repository = repo_root(&canonical_cwd).ok();
    let prefix_path = repository.as_deref().unwrap_or(&canonical_cwd);
    let mut configured = None;
    for (raw_anchor, raw_directory) in &cfg.journal_dirs {
        let anchor_path = config::expand_tilde(raw_anchor)?;
        if !anchor_path.is_absolute() {
            bail!("journal path scope must be absolute: {raw_anchor:?}");
        }
        let Ok(anchor) = std::fs::canonicalize(&anchor_path) else {
            continue;
        };
        if !prefix_path.starts_with(&anchor) {
            continue;
        }
        let depth = anchor.components().count();
        if configured
            .as_ref()
            .is_none_or(|(best_depth, _, _)| depth > *best_depth)
        {
            configured = Some((depth, anchor, config::expand_tilde(raw_directory)?));
        }
    }
    if let Some((_, anchor, directory)) = configured {
        let is_relative = !directory.is_absolute();
        let resolved_anchor = if is_relative {
            prefix_path.to_path_buf()
        } else {
            anchor
        };
        return Ok(JournalResolution {
            directory: anchor_journal_destination(cwd, directory)?,
            source: ResolutionSource::ConfigPrefix,
            anchor: Some(resolved_anchor),
            relative_config_prefix: is_relative,
        });
    }
    if let Some(root) = repository {
        return Ok(JournalResolution {
            directory: cfg.ai_home.join("journals").join(config::path_slug(&root)),
            source: ResolutionSource::Git,
            anchor: Some(root),
            relative_config_prefix: false,
        });
    }

    // A local projection can verify the directory at the exact project slug.
    // Discovering a different binding would require enumerating other journals.
    if matches!(search, JournalSearch::Local) {
        let directory =
            crate::registry::journals_root(&cfg).join(config::path_slug(&canonical_cwd));
        if !directory.is_dir()
            || recorded_anchor(&directory)?.is_some_and(|a| Path::new(&a) != canonical_cwd)
        {
            bail!("no local journal resolved for {}. Set ARC_JOURNAL_DIR to select a binding without a registry scan",canonical_cwd.display());
        }
        return Ok(JournalResolution {
            directory,
            source: ResolutionSource::SluggedPath,
            anchor: Some(canonical_cwd),
            relative_config_prefix: false,
        });
    }

    if let Some((directory, source)) = rootless_journal(&cfg, &canonical_cwd)? {
        return Ok(JournalResolution {
            directory,
            source,
            anchor: Some(canonical_cwd),
            relative_config_prefix: false,
        });
    }

    if is_journal_directory(&canonical_cwd)? {
        if let Some(anchor) = recorded_anchor(&canonical_cwd)? {
            bail!(
                "{} is a journal directory for the project at {anchor}; run this command \
                 from that checkout, or set ARC_JOURNAL_DIR",
                canonical_cwd.display()
            );
        }
        bail!(
            "{} holds journal artifacts but records no project checkout; run this command \
             from the project checkout, or set ARC_JOURNAL_DIR",
            canonical_cwd.display()
        );
    }

    let proposed = crate::registry::journals_root(&cfg).join(config::path_slug(&canonical_cwd));
    if matches!(search, JournalSearch::Bind) {
        return Ok(JournalResolution {
            directory: proposed,
            source: ResolutionSource::SluggedPath,
            anchor: Some(canonical_cwd),
            relative_config_prefix: false,
        });
    }
    let proposed_status = if proposed.is_dir() {
        match recorded_anchor(&proposed)? {
            Some(other) => format!("exists, bound to {other}"),
            None => "exists".to_string(),
        }
    } else if proposed.exists() {
        "exists".to_string()
    } else {
        "does not exist".to_string()
    };
    bail!(
        "cannot resolve a stable journal anchor from {}: checked ARC_JOURNAL_DIR \
         (environment), [journals.dirs] path prefixes (config), Git discovery, recorded \
         anchors, and the candidate slug journal {} ({}); no source matched; \
         run `arc journal bind` from this directory to create a durable anchor at {}; \
         set ARC_JOURNAL_DIR for a per-invocation override (records no anchor), or add an \
         absolute [journals.dirs] path-prefix entry to {} (a path-prefix entry covering a \
         directory with repositories beneath it will shadow their Git discovery)",
        canonical_cwd.display(),
        proposed.display(),
        proposed_status,
        proposed.display(),
        cfg.config_path.display()
    )
}

pub(crate) fn is_journal_directory(dir: &Path) -> Result<bool> {
    if dir.join("events.jsonl").is_file() || bindings_path(dir).is_file() {
        return Ok(true);
    }
    Ok(std::fs::read_dir(dir)?.filter_map(Result::ok).any(|entry| {
        parse_artifact_name(&entry.file_name().to_string_lossy())
            .is_some_and(|(stamp, _, _)| parse_artifact_timestamp(&stamp).is_some())
    }))
}

pub(super) fn bind(ctx: &Ctx, dir: Option<&Path>) -> Result<i32> {
    if std::env::var_os("ARC_JOURNAL_DIR").is_some() {
        bail!("journal bind requires ARC_JOURNAL_DIR to be unset; the override does not record a binding");
    }
    let requested = dir.map_or_else(|| ctx.cwd.clone(), |dir| ctx.cwd.join(dir));
    let anchor = std::fs::canonicalize(&requested).with_context(|| {
        format!(
            "cannot bind directory {}: it must exist",
            requested.display()
        )
    })?;
    if !anchor.is_dir() {
        bail!("cannot bind {}: not a directory", anchor.display());
    }
    let cfg = config::load()?;
    if anchor.starts_with(config::resolved(&cfg.ai_home)) {
        bail!(
            "cannot bind {}: inside arc's home {}",
            anchor.display(),
            cfg.ai_home.display()
        );
    }
    for (_, journal) in crate::registry::known_journals(&cfg)? {
        if anchor.starts_with(config::resolved(&journal)) {
            bail!(
                "cannot bind {}: inside journal {}",
                anchor.display(),
                journal.display()
            );
        }
    }
    for ancestor in anchor.ancestors() {
        if is_journal_directory(ancestor)? {
            bail!(
                "cannot bind {}: inside journal {}",
                anchor.display(),
                ancestor.display()
            );
        }
    }
    if let Some(journal) = recorded_anchor_journal(&cfg, &anchor)? {
        bail!(
            "{} is already bound to {}",
            anchor.display(),
            journal.display()
        );
    }
    let resolution = resolve_with(&anchor, JournalSearch::Bind)?;
    if !matches!(resolution.source, ResolutionSource::SluggedPath) {
        bail!(
            "{} already has a journal at {} (source: {}); no binding created",
            anchor.display(),
            resolution.directory.display(),
            resolution.source.as_str()
        );
    }
    let journal = resolution.directory;
    if let Some(recorded) = recorded_anchor(&journal)? {
        bail!(
            "{} is already bound to {recorded}; cannot bind {}",
            journal.display(),
            anchor.display()
        );
    }
    let _events = lock_journal_events(&journal)?;
    if let Some(recorded) = recorded_anchor(&journal)? {
        bail!(
            "{} is already bound to {recorded}; cannot bind {}",
            journal.display(),
            anchor.display()
        );
    }
    let (harness, session) = identity(ctx);
    write_binding(
        &journal,
        &JournalBinding {
            schema: BINDING_SCHEMA.to_string(),
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            event: "bound".to_string(),
            anchor: anchor.display().to_string(),
            previous_anchor: None,
            harness,
            session,
            reason: None,
        },
    )?;
    println!("{}", journal.display());
    Ok(0)
}

/// The journal for a directory Git and config cannot anchor, in order of how
/// much the answer is stated rather than derived.
///
/// A binding is the journal's own statement of which project it belongs to,
/// so it is consulted first and an ambiguous one is refused. Failing that, the
/// journal named by slugging this very directory is the one arc would itself
/// create here, which is a forward computation rather than a guess — but only
/// while that journal states nothing about who owns it. A journal that names
/// some other anchor has already answered the question, and answered it `no`.
///
/// `unslug`'s reverse direction is deliberately absent: reversing a lossy slug
/// into a path by walking the filesystem is an inference, and a resolver
/// acting on one could open another project's journal.
pub(super) fn rootless_journal(
    cfg: &config::Config,
    canonical_cwd: &Path,
) -> Result<Option<(PathBuf, ResolutionSource)>> {
    if let Some(directory) = recorded_anchor_journal(cfg, canonical_cwd)? {
        return Ok(Some((directory, ResolutionSource::RecordedAnchor)));
    }
    let slugged = crate::registry::journals_root(cfg).join(config::path_slug(canonical_cwd));
    if slugged.is_dir() && recorded_anchor(&slugged)?.is_none() {
        return Ok(Some((slugged, ResolutionSource::SluggedPath)));
    }
    Ok(None)
}

/// Find the one root journal whose binding names `canonical_cwd`.
///
/// More than one matching statement is unsafe to resolve.
pub(super) fn recorded_anchor_journal(
    cfg: &config::Config,
    canonical_cwd: &Path,
) -> Result<Option<PathBuf>> {
    let mut matches = Vec::new();
    for (_, directory) in crate::registry::journal_directories(cfg)? {
        let Some(recorded) = recorded_anchor(&directory)? else {
            continue;
        };
        if Path::new(&recorded) == canonical_cwd {
            matches.push(directory);
        }
    }

    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => {
            let journals = matches
                .iter()
                .map(|directory| directory.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "cannot resolve journal for {}: multiple journals record this anchor: {}",
                canonical_cwd.display(),
                journals
            )
        }
    }
}

/// The main repository root, shared by every worktree. Keying the archive
/// off this (never a worktree path) means two worktrees of one repo always
/// resolve to the same directory.
/// Anchor a journal destination so every checkout of one repository reads the
/// same directory. A relative destination — from `ARC_JOURNAL_DIR` or a
/// configured scope — would otherwise be joined to whatever the caller's cwd
/// happens to be, which is the one input that can still send the primary and
/// a linked worktree to different journals. Outside a repository there is no
/// shared root, so the cwd is the only anchor available.
pub(crate) fn anchor_journal_destination(cwd: &Path, directory: PathBuf) -> Result<PathBuf> {
    if directory.is_absolute() {
        return Ok(directory);
    }
    let base = match std::fs::canonicalize(cwd) {
        Ok(canonical) => repo_root(&canonical).unwrap_or(canonical),
        Err(_) => cwd.to_path_buf(),
    };
    Ok(base.join(directory))
}

/// Effective journal directory and owning project anchor resolved for an
/// existing project path without honoring `ARC_JOURNAL_DIR`, together with the
/// winning `[journals.dirs]` prefix when a relative configured rule matched.
pub(crate) struct ResolvedProjectJournal {
    pub directory: PathBuf,
    pub anchor: PathBuf,
    pub relative_config_prefix: Option<PathBuf>,
}

/// Resolve the effective journal directory for an existing project path under
/// `cfg`, matching `resolve` without honoring `ARC_JOURNAL_DIR`.
pub(crate) fn resolve_project_dir_without_env(cfg: &config::Config, cwd: &Path) -> Result<PathBuf> {
    Ok(resolve_project_journal_without_env(cfg, cwd)?.directory)
}

/// Resolve the effective journal directory, effective project anchor, and
/// winning relative prefix for an existing project path under `cfg`, matching
/// `resolve` without honoring `ARC_JOURNAL_DIR`.
pub(crate) fn resolve_project_journal_without_env(
    cfg: &config::Config,
    cwd: &Path,
) -> Result<ResolvedProjectJournal> {
    let canonical_cwd = std::fs::canonicalize(cwd)
        .with_context(|| format!("cannot canonicalize journal cwd {}", cwd.display()))?;
    let repository = repo_root(&canonical_cwd).ok();
    let prefix_path = repository.as_deref().unwrap_or(&canonical_cwd);
    let mut configured = None;
    for (raw_anchor, raw_directory) in &cfg.journal_dirs {
        let anchor_path = config::expand_tilde(raw_anchor)?;
        if !anchor_path.is_absolute() {
            continue;
        }
        let Ok(anchor) = std::fs::canonicalize(&anchor_path) else {
            continue;
        };
        if !prefix_path.starts_with(&anchor) {
            continue;
        }
        let depth = anchor.components().count();
        if configured
            .as_ref()
            .is_none_or(|(best_depth, _, _)| depth > *best_depth)
        {
            configured = Some((depth, anchor, config::expand_tilde(raw_directory)?));
        }
    }
    if let Some((_, anchor, directory)) = configured {
        let relative_config_prefix = (!directory.is_absolute()).then_some(anchor);
        return Ok(ResolvedProjectJournal {
            directory: anchor_journal_destination(&canonical_cwd, directory)?,
            anchor: prefix_path.to_path_buf(),
            relative_config_prefix,
        });
    }
    if let Some(root) = repository {
        return Ok(ResolvedProjectJournal {
            directory: cfg.ai_home.join("journals").join(config::path_slug(&root)),
            anchor: root,
            relative_config_prefix: None,
        });
    }
    if let Some((directory, _)) = rootless_journal(cfg, &canonical_cwd)? {
        return Ok(ResolvedProjectJournal {
            directory,
            anchor: canonical_cwd,
            relative_config_prefix: None,
        });
    }
    bail!(
        "cannot resolve a stable journal anchor from {}",
        canonical_cwd.display()
    )
}

pub(super) fn repo_root(cwd: &Path) -> Result<PathBuf> {
    let common = gitio::common_dir(cwd)?;
    let root = if common.file_name().is_some_and(|n| n == ".git") {
        common.parent().unwrap_or(&common).to_path_buf()
    } else {
        common
    };
    Ok(root)
}

/// A topic is kebab-case-safe when it is one or more lowercase
/// alphanumeric segments joined by single hyphens (no leading, trailing,
/// or doubled hyphens). This keeps filenames parseable and unambiguous.
pub(super) fn valid_topic(topic: &str) -> bool {
    if topic.is_empty() {
        return false;
    }
    let mut prev_hyphen = true; // guards a leading hyphen
    for ch in topic.chars() {
        if ch == '-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen // guards a trailing hyphen
}
