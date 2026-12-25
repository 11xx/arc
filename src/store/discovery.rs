use super::*;

/// Distinguish an actual non-repository directory from one whose Git metadata
/// could not be read, using the same `GIT_CEILING_DIRECTORIES` scope as Git.
pub(super) fn check_git_markers(cwd: &Path, error: anyhow::Error) -> Result<()> {
    let limits = std::env::var_os("GIT_CEILING_DIRECTORIES").unwrap_or_default();
    let ceilings: Vec<_> = std::env::split_paths(&limits)
        .filter(|path| path.is_absolute())
        .map(|path| crate::config::resolved(&path))
        .collect();
    let resolved_cwd = crate::config::resolved(cwd);
    for ancestor in resolved_cwd.ancestors() {
        if ancestor != resolved_cwd && ceilings.iter().any(|limit| limit == ancestor) {
            break;
        }
        let marker = ancestor.join(".git");
        match marker.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("cannot inspect {}", marker.display()));
            }
            Ok(_) => {
                return Err(error).with_context(|| {
                    format!("cannot resolve Git metadata at {}", marker.display())
                });
            }
        }
    }
    Ok(())
}

/// Verify that a ledger root lacking `config.json` is genuinely absent or an
/// empty readable directory rather than a broken symlink, file, or unreadable
/// directory.
pub(super) fn check_absent_root(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", root.display())),
        Ok(_) => {
            let meta =
                fs::metadata(root).with_context(|| format!("cannot inspect {}", root.display()))?;
            if !meta.is_dir() {
                bail!("ledger root {} is not a directory", root.display());
            }
            fs::read_dir(root).with_context(|| format!("cannot read {}", root.display()))?;
            Ok(())
        }
    }
}

impl Store {
    /// Locate (creating on first use) the store for the repository
    /// containing `cwd`. Precedence: `ARC_DATA_DIR` (exact directory for
    /// exactly one repository) > configured `data_root` (per-repo slug
    /// subdirectory, sandbox-friendly) > the repository's Git common dir.
    pub fn discover(cwd: &Path) -> Result<Store> {
        Self::discover_with(cwd, false)
    }

    /// Locate the store as `discover` does, for a command that records
    /// nothing. The invoking checkout's policy governs only appends, so it is
    /// never parsed here: a checkout whose policy is unreadable can still be
    /// reported on, and every append through this handle is refused.
    pub fn discover_for_reading(cwd: &Path) -> Result<Store> {
        Self::discover_with(cwd, true)
    }

    /// Locate a partner repository's store from its anchor directory, resolving
    /// its own ledger root rather than reusing any single-repository
    /// `ARC_DATA_DIR` override meant for the caller's checkout.
    pub fn discover_for_partner(anchor: &Path, read_only: bool) -> Result<Store> {
        let root = Self::resolve_root_for_partner(anchor)?;
        Self::discover_at_root(anchor, root, read_only)
    }

    /// Open held history without initializing or repairing ledger files.
    pub fn discover_existing_for_reading(cwd: &Path) -> Result<Option<Store>> {
        let mut store = Self::open_at_for(&Self::resolve_root(cwd)?, cwd)?;
        if let Some(store) = store.as_mut() {
            store.read_only = true;
        }
        Ok(store)
    }

    /// Inspect whether a change ledger exists for `cwd` without creating any
    /// directory, config file, lock file, or Git ref.
    pub fn ledger_status(cwd: &Path) -> LedgerStatus {
        let root = match Self::resolve_root(cwd) {
            Ok(root) => root,
            Err(error) if error.is::<gitio::OutsideRepository>() => {
                return match check_git_markers(cwd, error) {
                    Ok(()) => LedgerStatus {
                        state: LedgerPresence::NoRepository,
                        ledger_exists: Some(false),
                        ledger_root: None,
                        repository_id: None,
                        change_count: None,
                        cause: None,
                    },
                    Err(unreadable) => LedgerStatus {
                        state: LedgerPresence::Unreadable,
                        ledger_exists: None,
                        ledger_root: None,
                        repository_id: None,
                        change_count: None,
                        cause: Some(format!("{unreadable:#}")),
                    },
                };
            }
            Err(error) => {
                return LedgerStatus {
                    state: LedgerPresence::Unreadable,
                    ledger_exists: None,
                    ledger_root: None,
                    repository_id: None,
                    change_count: None,
                    cause: Some(format!("{error:#}")),
                };
            }
        };
        match Self::open_at_for(&root, cwd) {
            Ok(Some(mut store)) => {
                store.read_only = true;
                match store.list_change_ids() {
                    Ok(ids) => LedgerStatus {
                        state: if ids.is_empty() {
                            LedgerPresence::Empty
                        } else {
                            LedgerPresence::Present
                        },
                        ledger_exists: Some(true),
                        ledger_root: Some(root),
                        repository_id: Some(store.repository_id),
                        change_count: Some(ids.len()),
                        cause: None,
                    },
                    Err(error) => LedgerStatus {
                        state: LedgerPresence::Unreadable,
                        ledger_exists: Some(true),
                        ledger_root: Some(root),
                        repository_id: Some(store.repository_id),
                        change_count: None,
                        cause: Some(format!("{error:#}")),
                    },
                }
            }
            Ok(None) => match check_absent_root(&root) {
                Ok(()) => LedgerStatus {
                    state: LedgerPresence::Absent,
                    ledger_exists: Some(false),
                    ledger_root: Some(root),
                    repository_id: None,
                    change_count: None,
                    cause: None,
                },
                Err(error) => LedgerStatus {
                    state: LedgerPresence::Unreadable,
                    ledger_exists: None,
                    ledger_root: Some(root),
                    repository_id: None,
                    change_count: None,
                    cause: Some(format!("{error:#}")),
                },
            },
            Err(error) => LedgerStatus {
                state: LedgerPresence::Unreadable,
                ledger_exists: None,
                ledger_root: Some(root),
                repository_id: None,
                change_count: None,
                cause: Some(format!("{error:#}")),
            },
        }
    }

    fn discover_with(cwd: &Path, read_only: bool) -> Result<Store> {
        let root = Self::resolve_root(cwd)?;
        Self::discover_at_root(cwd, root, read_only)
    }

    fn discover_at_root(cwd: &Path, root: PathBuf, read_only: bool) -> Result<Store> {
        // Read the invoking checkout's policy before creating anything. An
        // unreadable local policy fails with the filesystem untouched, and
        // repository-wide appends have no change target to read instead.
        let checkout = gitio::toplevel(cwd).ok();
        let (require_declared_actor, require_declared_actor_sources, review_clearance) =
            match checkout {
                Some(top) if !read_only => {
                    let policy = crate::policy::load(&top)?;
                    let required = policy.policy.require_declared_actor;
                    let sources = if required {
                        policy
                            .sources
                            .sources_for("policy.require_declared_actor=true")
                    } else {
                        Vec::new()
                    };
                    (required, sources, policy.policy.review_clearance)
                }
                // A read appends nothing, so it honours no append policy, but
                // it projects discharge under the clearance rule in force. A
                // policy it cannot read leaves the stricter rule.
                Some(top) => (
                    false,
                    Vec::new(),
                    crate::policy::load(&top)
                        .map(|policy| policy.policy.review_clearance)
                        .unwrap_or(crate::policy::ReviewClearance::Assessed),
                ),
                None => (
                    false,
                    Vec::new(),
                    crate::policy::operator_clearance(&crate::policy::operator_path(cwd)?),
                ),
            };
        create_private_dir(&root)?;
        let config_path = root.join("config.json");
        let repository_id = match fs::read(&config_path) {
            Ok(bytes) => {
                let cfg: StoreConfig =
                    serde_json::from_slice(&bytes).context("malformed arc config.json")?;
                ensure_readable_format(cfg.schema_version, &config_path)?;
                cfg.repository_id
            }
            Err(_) => {
                let cfg = StoreConfig {
                    schema_version: 1,
                    repository_id: ids::new_identifier(),
                    created_at: chrono::Utc::now(),
                };
                write_exclusive(&config_path, &serde_json::to_vec_pretty(&cfg)?).or_else(|_| {
                    // Lost a creation race: the winner's config is authoritative.
                    fs::read(&config_path)
                        .map(|_| ())
                        .context("arc config.json unreadable after creation race")
                })?;
                let cfg: StoreConfig = serde_json::from_slice(&fs::read(&config_path)?)?;
                // The winner of a creation race may be a newer build, so the
                // config now on disk is not necessarily the one written above.
                ensure_readable_format(cfg.schema_version, &config_path)?;
                cfg.repository_id
            }
        };
        let store = Store {
            operator_policy_path: Some(crate::policy::operator_path(cwd)?),
            root,
            repository_id,
            require_declared_actor,
            require_declared_actor_sources,
            review_clearance,
            read_only,
        };
        store.repair_missing_format_three_stamp()?;
        Ok(store)
    }

    /// Open an existing store at an exact root directory, read-only. Returns
    /// `None` when the directory is not an arc store (no `config.json`), so
    /// callers scanning a `data_root` can skip non-store entries. Never
    /// creates anything.
    pub fn open_at(root: &Path) -> Result<Option<Store>> {
        match Self::repository_id_at(root)? {
            Some(repository_id) => Ok(Some(Store {
                operator_policy_path: Some(root.join("operator-policy.toml")),
                root: root.to_path_buf(),
                repository_id,
                require_declared_actor: false,
                require_declared_actor_sources: Vec::new(),
                review_clearance: crate::policy::operator_clearance(
                    &root.join("operator-policy.toml"),
                ),
                read_only: false,
            })),
            None => Ok(None),
        }
    }

    pub fn open_at_for(root: &Path, cwd: &Path) -> Result<Option<Store>> {
        let mut store = Self::open_at(root)?;
        if let Some(store) = &mut store {
            let operator = crate::policy::operator_path(cwd)?;
            store.review_clearance = crate::policy::operator_clearance(&operator);
            store.operator_policy_path = Some(operator);
        }
        Ok(store)
    }

    pub fn resolve_root(cwd: &Path) -> Result<PathBuf> {
        if let Some(dir) = std::env::var_os("ARC_DATA_DIR") {
            return Ok(PathBuf::from(dir));
        }
        Self::resolve_root_for_partner(cwd)
    }

    fn resolve_root_for_partner(cwd: &Path) -> Result<PathBuf> {
        let config = crate::config::load()?;
        let common = gitio::common_dir(cwd)
            .context("not inside a Git repository (and no path override is set)")?;
        Ok(Self::root_for_common_dir(&config, &common))
    }

    pub(crate) fn root_for_common_dir(config: &crate::config::Config, common: &Path) -> PathBuf {
        if let Some(data_root) = &config.data_root {
            // Key by the main repository path (the common dir's parent),
            // never a worktree path: all worktrees share one ledger.
            let repo_path = if common.file_name().is_some_and(|n| n == ".git") {
                common.parent().unwrap_or(common)
            } else {
                common
            };
            return data_root.join(crate::config::path_slug(repo_path));
        }
        common.join("arc")
    }
}
