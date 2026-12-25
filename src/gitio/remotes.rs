use super::*;

/// How a remote-tracking ref relates to a local branch according to every
/// remote's `remote.<name>.fetch` refspecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteRefOwnership {
    /// Every active fetch refspec writing this tracking ref maps directly from
    /// `refs/heads/<branch>`.
    DirectOwn,
    /// Unambiguously proven by `remote.<name>.fetch` to track a namespaced
    /// delivery ref `refs/heads/<ns>/<branch>` mapped to local `<branch>`.
    ProvenNamespacedOwn { remote: String, source: String },
    /// Not proven to belong exclusively to `<branch>` (missing mapping,
    /// unrelated branch, ambiguous/overlapping mappings, or protected branch).
    Other {
        /// Local branch names this tracking ref corresponds to (directly or via
        /// a namespace mapping), used for target-branch protection.
        mapped_branches: BTreeSet<String>,
    },
}

/// One remote's fetch refspecs: where its refs are written, and which of its
/// refs a negative refspec leaves out.
#[derive(Default)]
pub(super) struct RemoteFetch {
    /// `(source, destination)` of each positive refspec.
    mapped: Vec<(String, String)>,
    /// Source patterns of the negative refspecs.
    excluded: Vec<String>,
}

impl RemoteFetch {
    fn is_excluded(&self, source: &str) -> bool {
        self.excluded
            .iter()
            .any(|pattern| glob_capture(pattern, source).is_some())
    }

    /// Local branch names proven for `source` (`refs/heads/<ns>/<local>`) via
    /// namespace-mapping refspecs on `remote`.
    fn namespace_mapped_local_branches(
        &self,
        remote: &str,
        source: &str,
        reference: Option<&str>,
    ) -> BTreeSet<String> {
        let mut locals = BTreeSet::new();
        if self.is_excluded(source) {
            return locals;
        }
        let Some(remote_branch) = source.strip_prefix("refs/heads/") else {
            return locals;
        };
        let remote_tracking_prefix = format!("refs/remotes/{remote}/");
        for (sp, dp) in &self.mapped {
            if sp.contains('*') && dp.contains('*') {
                let Some(ns) = sp
                    .strip_prefix("refs/heads/")
                    .and_then(|rest| rest.strip_suffix("/*"))
                    .filter(|ns| !ns.is_empty() && !ns.contains('*'))
                else {
                    continue;
                };
                let Some(local) = glob_capture(sp, source).filter(|local| !local.is_empty()) else {
                    continue;
                };
                let strips_to_local = dp == "refs/heads/*"
                    || dp
                        .strip_prefix("refs/remotes/")
                        .and_then(|rest| rest.strip_suffix("/*"))
                        .is_some_and(|dest_prefix| {
                            !dest_prefix.contains('*')
                                && dest_strips_namespace(remote, dest_prefix, ns)
                        });
                if strips_to_local {
                    locals.insert(local.to_string());
                }
            } else if !sp.contains('*') && !dp.contains('*') && sp == source {
                if let Some(local) = dp.strip_prefix("refs/heads/") {
                    if namespace_stripped_branch(remote_branch, local).is_some() {
                        locals.insert(local.to_string());
                    }
                } else if reference == Some(dp.as_str()) {
                    if let Some(local) = dp.strip_prefix(&remote_tracking_prefix) {
                        if namespace_stripped_branch(remote_branch, local).is_some() {
                            locals.insert(local.to_string());
                        }
                    }
                }
            }
        }
        locals
    }

    /// Any local branch `refs/heads/<name>` that a positive non-excluded
    /// refspec on this remote maps `source` into directly.
    fn direct_head_targets(&self, source: &str) -> BTreeSet<String> {
        let mut targets = BTreeSet::new();
        if self.is_excluded(source) {
            return targets;
        }
        for (sp, dp) in &self.mapped {
            let Some(captured) = glob_capture(sp, source) else {
                continue;
            };
            let dest = dp.replacen('*', captured, 1);
            if let Some(local) = dest.strip_prefix("refs/heads/").filter(|s| !s.is_empty()) {
                targets.insert(local.to_string());
            }
        }
        targets
    }

    /// Every non-excluded namespaced remote source `refs/heads/<ns>/<branch>`
    /// that a namespace-mapping refspec on `remote` maps to `branch`.
    fn sources_namespace_mapped_to_branch(&self, remote: &str, branch: &str) -> BTreeSet<String> {
        let mut sources = BTreeSet::new();
        let exact_head = format!("refs/heads/{branch}");
        let exact_tracking = format!("refs/remotes/{remote}/{branch}");
        for (sp, dp) in &self.mapped {
            if sp.contains('*') && dp.contains('*') {
                let Some(ns) = sp
                    .strip_prefix("refs/heads/")
                    .and_then(|rest| rest.strip_suffix("/*"))
                    .filter(|ns| !ns.is_empty() && !ns.contains('*'))
                else {
                    continue;
                };
                let strips_to_local = dp == "refs/heads/*"
                    || dp
                        .strip_prefix("refs/remotes/")
                        .and_then(|rest| rest.strip_suffix("/*"))
                        .is_some_and(|dest_prefix| {
                            !dest_prefix.contains('*')
                                && dest_strips_namespace(remote, dest_prefix, ns)
                        });
                if strips_to_local {
                    let candidate = format!("refs/heads/{ns}/{branch}");
                    if !self.is_excluded(&candidate) {
                        sources.insert(candidate);
                    }
                }
            } else if !sp.contains('*')
                && !dp.contains('*')
                && (dp == &exact_head || dp == &exact_tracking)
            {
                if let Some(remote_branch) = sp.strip_prefix("refs/heads/") {
                    if namespace_stripped_branch(remote_branch, branch).is_some()
                        && !self.is_excluded(sp)
                    {
                        sources.insert(sp.clone());
                    }
                }
            }
        }
        sources
    }
}

/// Non-empty namespace prefix `<ns>` when `remote_branch == "<ns>/<local_branch>"`.
pub(super) fn namespace_stripped_branch<'a>(
    remote_branch: &'a str,
    local_branch: &str,
) -> Option<&'a str> {
    if local_branch.is_empty() {
        return None;
    }
    remote_branch
        .strip_suffix(local_branch)?
        .strip_suffix('/')
        .filter(|ns| !ns.is_empty())
}

/// Whether `refs/remotes/<dest_prefix>/*` strips namespace `<ns>` on `remote`
/// (true for `refs/remotes/<remote>/*` or any other non-empty prefix that does
/// not mirror `<ns>` as its own trailing path component).
pub(super) fn dest_strips_namespace(remote: &str, dest_prefix: &str, ns: &str) -> bool {
    !dest_prefix.is_empty()
        && (dest_prefix == remote
            || (dest_prefix != ns && !dest_prefix.ends_with(&format!("/{ns}"))))
}

/// Every remote's `remote.<name>.fetch` refspecs, to read a remote-tracking
/// ref back to the ref a fetch writes it from.
pub struct FetchMap(BTreeMap<String, RemoteFetch>);

impl FetchMap {
    /// The refspecs the repository's configuration gives its remotes.
    pub fn read(cwd: &Path) -> Result<Self> {
        let entries = config_entries(cwd, r"^remote\..+\.fetch$")?;
        Ok(Self::from_refspecs(entries.iter().filter_map(
            |(key, refspec)| {
                let remote = key.strip_prefix("remote.")?.strip_suffix(".fetch")?;
                Some((remote, refspec.as_str()))
            },
        )))
    }

    /// The refspecs as `(remote, refspec)` pairs. A refspec Git would reject
    /// or that fetches into no ref maps nothing: one with an empty side, more
    /// than one `*` in a side, or a `*` in one side only.
    pub fn from_refspecs<'a>(refspecs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut remotes: BTreeMap<String, RemoteFetch> = BTreeMap::new();
        for (remote, refspec) in refspecs {
            let fetch = remotes.entry(remote.to_string()).or_default();
            if let Some(pattern) = refspec.strip_prefix('^') {
                if pattern.matches('*').count() <= 1 && !pattern.contains(':') {
                    fetch.excluded.push(pattern.to_string());
                }
                continue;
            }
            let refspec = refspec.strip_prefix('+').unwrap_or(refspec);
            let Some((source, destination)) = refspec.split_once(':') else {
                continue;
            };
            let globs = destination.matches('*').count();
            if !source.is_empty()
                && !destination.is_empty()
                && globs <= 1
                && source.matches('*').count() == globs
            {
                fetch
                    .mapped
                    .push((source.to_string(), destination.to_string()));
            }
        }
        Self(remotes)
    }

    /// The `(remote, source ref)` pairs whose fetch writes `reference`: a
    /// remote's refspec maps the ref through its destination, and no negative
    /// refspec of that remote excludes the source. Several pairs when several
    /// refspecs write the one ref; none when no refspec does, as for a ref
    /// left by an earlier configuration or made by hand.
    pub fn sources(&self, reference: &str) -> Vec<(&str, String)> {
        let mut found = Vec::new();
        for (remote, fetch) in &self.0 {
            for (source, destination) in &fetch.mapped {
                let Some(captured) = glob_capture(destination, reference) else {
                    continue;
                };
                let source = source.replacen('*', captured, 1);
                if !fetch.is_excluded(&source) {
                    found.push((remote.as_str(), source));
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Classify whether `reference` (under `refs/remotes/`) is proven by
    /// `remote.<name>.fetch` to belong exclusively to `branch`.
    ///
    /// - `DirectOwn`: every active fetch source writing `reference` is
    ///   `refs/heads/<branch>`.
    /// - `ProvenNamespacedOwn`: `branch` is not in `protected_branches`,
    ///   exactly one `(remote, source)` writes `reference`, `source` is
    ///   `refs/heads/<ns>/<branch>` (non-empty `<ns>`), `remote`'s fetch
    ///   refspecs unambiguously map `source` solely to `branch` (and map no
    ///   other namespaced source to `branch`).
    /// - `Other`: everything else (unproven tracking refs, ambiguous or
    ///   overlapping mappings, unrelated branches, or protected targets),
    ///   carrying all directly and namespace-mapped local branch names so
    ///   target-branch protection still catches them.
    pub fn classify_remote_ref(
        &self,
        reference: &str,
        branch: &str,
        protected_branches: &BTreeSet<String>,
    ) -> RemoteRefOwnership {
        let sources = self.sources(reference);
        if sources.is_empty() {
            return RemoteRefOwnership::Other {
                mapped_branches: BTreeSet::new(),
            };
        }
        let mut mapped_branches = BTreeSet::new();
        for (remote, source) in &sources {
            if let Some(direct) = source.strip_prefix("refs/heads/").filter(|s| !s.is_empty()) {
                mapped_branches.insert(direct.to_string());
            }
            if let Some(fetch) = self.0.get(*remote) {
                mapped_branches.extend(fetch.namespace_mapped_local_branches(
                    remote,
                    source,
                    Some(reference),
                ));
                mapped_branches.extend(fetch.direct_head_targets(source));
            }
        }
        let own_source = format!("refs/heads/{branch}");
        if sources.iter().all(|(_, source)| source == &own_source) {
            return RemoteRefOwnership::DirectOwn;
        }
        if !protected_branches.contains(branch) && sources.len() == 1 {
            let (remote, source) = &sources[0];
            if let Some(remote_branch) = source.strip_prefix("refs/heads/") {
                if namespace_stripped_branch(remote_branch, branch).is_some() {
                    if let Some(fetch) = self.0.get(*remote) {
                        let mut forward_locals =
                            fetch.namespace_mapped_local_branches(remote, source, Some(reference));
                        let direct_heads = fetch.direct_head_targets(source);
                        // Reject when the same source also maps directly to any
                        // local branch other than `branch`.
                        let conflicting_direct_head =
                            direct_heads.iter().any(|local| local != branch);
                        forward_locals.extend(direct_heads);
                        let reverse_sources =
                            fetch.sources_namespace_mapped_to_branch(remote, branch);
                        if !conflicting_direct_head
                            && forward_locals.len() == 1
                            && forward_locals.contains(branch)
                            && reverse_sources.len() == 1
                            && reverse_sources.contains(source)
                        {
                            return RemoteRefOwnership::ProvenNamespacedOwn {
                                remote: (*remote).to_string(),
                                source: source.clone(),
                            };
                        }
                    }
                }
            }
        }
        RemoteRefOwnership::Other { mapped_branches }
    }
}

/// Build a self-contained standard Git bundle (`# v2 git bundle` for sha1,
/// `# v3 git bundle` with `@object-format=sha256` for sha256) advertising
/// `refs` (each `(refname, oid)`) and packing their full Git object closure
/// (commits, trees, blobs, and tags) without writing any refs or objects in
/// `cwd`.
pub fn write_git_bundle(cwd: &Path, refs: &[(String, String)]) -> Result<Vec<u8>> {
    if refs.is_empty() {
        bail!("cannot write an empty Git bundle");
    }
    let object_format = git(cwd, &["rev-parse", "--show-object-format"])?;
    let mut bundle = Vec::new();
    match object_format.as_str() {
        "sha1" => bundle.extend_from_slice(b"# v2 git bundle\n"),
        "sha256" => bundle.extend_from_slice(b"# v3 git bundle\n@object-format=sha256\n"),
        other => bail!("unsupported Git object format {other:?} for Git bundle"),
    }
    let mut ordered: BTreeMap<&str, &str> = BTreeMap::new();
    let mut unique_oids: BTreeSet<&str> = BTreeSet::new();
    for (name, oid) in refs {
        if let Some(existing) = ordered.insert(name.as_str(), oid.as_str()) {
            if existing != oid.as_str() {
                bail!("conflicting OIDs for Git bundle ref {name:?}: {existing} vs {oid}");
            }
        }
        unique_oids.insert(oid.as_str());
    }
    for (name, oid) in &ordered {
        bundle.extend_from_slice(oid.as_bytes());
        bundle.push(b' ');
        bundle.extend_from_slice(name.as_bytes());
        bundle.push(b'\n');
    }
    bundle.push(b'\n');

    let mut rev_input = Vec::new();
    for oid in &unique_oids {
        rev_input.extend_from_slice(oid.as_bytes());
        rev_input.push(b'\n');
    }
    let rev_list_out = run_git_piped(cwd, &["rev-list", "--objects", "--stdin"], rev_input)
        .context("failed to enumerate Git objects for bundle")?;
    let pack = run_git_piped(cwd, &["pack-objects", "--stdout", "--quiet"], rev_list_out)
        .context("failed to pack Git objects for bundle")?;
    bundle.extend_from_slice(&pack);
    Ok(bundle)
}

pub(super) fn run_git_piped(cwd: &Path, args: &[&str], input: Vec<u8>) -> Result<Vec<u8>> {
    let mut command = git_command_for(cwd);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _answers = answers::command_scope(&command);
    let mut child = command
        .counted_spawn()
        .with_context(|| format!("cannot run git {}", args.join(" ")))?;
    let mut stdin = child
        .stdin
        .take()
        .with_context(|| format!("git {} has no stdin", args.join(" ")))?;
    let writer = thread::spawn(move || crate::process_group::write_input(&mut stdin, &input));
    let out = child
        .wait_with_output()
        .with_context(|| format!("git {} failed", args.join(" ")))?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("git {} writer thread panicked", args.join(" ")))??;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// What the `*` of a refspec pattern stands for in `name` (empty for a
/// pattern without one), or None where the pattern does not match it.
pub(super) fn glob_capture<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        None => (pattern == name).then_some(""),
        Some((head, tail)) => name.strip_prefix(head)?.strip_suffix(tail),
    }
}
