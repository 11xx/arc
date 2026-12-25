//! Observed preparation effects, including writes preceding ledger publication.
use super::accept_checkout::Allocation;
use super::*;
use crate::rewrite::RewriteIntent;

#[derive(Default, Serialize)]
pub(super) struct Effects {
    pub refs: Vec<RefEffect>,
    pub objects: Vec<ObjectEffect>,
    pub worktrees_added: Vec<CheckoutEffect>,
    pub worktrees_removed: Vec<CheckoutEffect>,
    pub owner_records: Vec<OwnerRecord>,
    pub pending_binding: Option<PendingBinding>,
    pub pending_rewrite: Option<PendingRewrite>,
    pub observation_errors: Vec<String>,
}

impl Effects {
    pub fn retained(&self) -> bool {
        !self.refs.is_empty()
            || !self.objects.is_empty()
            || !self.worktrees_added.is_empty()
            || !self.worktrees_removed.is_empty()
            || !self.owner_records.is_empty()
            || self.pending_binding.is_some()
            || self.pending_rewrite.is_some()
    }
}

#[derive(Serialize)]
pub(super) struct RefEffect {
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Serialize)]
pub(super) struct ObjectEffect {
    pub oid: String,
    pub kind: String,
}

#[derive(Serialize)]
pub(super) struct CheckoutEffect {
    pub path: PathBuf,
    pub branch: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Invocation {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
}

#[derive(Serialize)]
pub(super) struct PendingRewrite {
    pub path: PathBuf,
    pub intent: RewriteIntent,
    pub ref_states: BTreeMap<String, Option<String>>,
    pub recorded_event_id: Option<String>,
    pub continuation: Invocation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct OwnerRecord {
    pub path: PathBuf,
    pub change_id: String,
    pub token: String,
}

#[derive(Serialize)]
pub(super) struct PendingBinding {
    #[serde(flatten)]
    pub allocation: Allocation,
    pub binding_event_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PackIndexStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    dev: u64,
    ino: u64,
}

type PackIndexCacheKey = (PathBuf, PackIndexStamp);
type PackIndexCache = BTreeMap<PackIndexCacheKey, std::sync::Arc<Vec<String>>>;

static PACK_INDEX_CACHE: std::sync::OnceLock<std::sync::Mutex<PackIndexCache>> =
    std::sync::OnceLock::new();

#[derive(Clone, Debug)]
struct OdbSnapshot {
    loose: BTreeSet<String>,
    packs: BTreeMap<PathBuf, (PackIndexStamp, std::sync::Arc<Vec<String>>)>,
}

#[derive(Default)]
pub(super) struct Observation {
    refs: Option<BTreeMap<String, String>>,
    odb: Option<OdbSnapshot>,
    worktrees: Option<BTreeMap<PathBuf, Option<String>>>,
    pub events: Option<BTreeSet<String>>,
    intent: Option<RewriteIntent>,
    owner: Option<Option<OwnerRecord>>,
    allocation: Option<Allocation>,
    pub errors: Vec<String>,
}

fn objects_directory(cwd: &Path) -> Result<PathBuf> {
    Ok(gitio::common_dir(cwd)?.join("objects"))
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn observe_odb(cwd: &Path) -> Result<OdbSnapshot> {
    use std::os::unix::fs::MetadataExt;
    let objects_dir = objects_directory(cwd)?;
    let entries = std::fs::read_dir(&objects_dir)
        .with_context(|| format!("cannot read object directory {}", objects_dir.display()))?;
    let mut loose = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(prefix) = file_name.to_str() else {
            continue;
        };
        if prefix.len() != 2 || !is_lower_hex(prefix) || !entry.file_type()?.is_dir() {
            continue;
        }
        let fanout = std::fs::read_dir(entry.path()).with_context(|| {
            format!(
                "cannot read loose object directory {}",
                entry.path().display()
            )
        })?;
        for obj in fanout {
            let obj = obj?;
            let name = obj.file_name();
            let Some(rest) = name.to_str() else {
                continue;
            };
            if matches!(rest.len(), 38 | 62) && is_lower_hex(rest) {
                loose.insert(format!("{prefix}{rest}"));
            }
        }
    }
    let mut packs = BTreeMap::new();
    let pack_dir = objects_dir.join("pack");
    match std::fs::read_dir(&pack_dir) {
        Ok(pack_entries) => {
            for entry in pack_entries {
                let entry = entry?;
                let path = entry.path();
                if path.extension().is_none_or(|ext| ext != "idx") {
                    continue;
                }
                // Git reads nothing through an index whose pack is missing.
                if !path.with_extension("pack").is_file() {
                    continue;
                }
                let meta = entry.metadata()?;
                let stamp = PackIndexStamp {
                    len: meta.len(),
                    modified: meta.modified().ok(),
                    dev: meta.dev(),
                    ino: meta.ino(),
                };
                let oids = cached_pack_index_oids(cwd, &path, &stamp)?;
                packs.insert(path, (stamp, oids));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read pack directory {}", pack_dir.display()))
        }
    }
    Ok(OdbSnapshot { loose, packs })
}

fn parse_pack_index_v2(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.len() < 1032 || &bytes[0..4] != b"\xfftOc" {
        return None;
    }
    if u32::from_be_bytes(bytes[4..8].try_into().ok()?) != 2 {
        return None;
    }
    let mut prev = 0u32;
    for slot in 0..256 {
        let start = 8 + slot * 4;
        let current = u32::from_be_bytes(bytes[start..start + 4].try_into().ok()?);
        if current < prev {
            return None;
        }
        prev = current;
    }
    let count = usize::try_from(prev).ok()?;
    if count == 0 {
        return (bytes.len() == 1032 + 40 || bytes.len() == 1032 + 64).then(Vec::new);
    }
    for hash_len in [20usize, 32usize] {
        let Some(names_end) = count
            .checked_mul(hash_len)
            .and_then(|n| 1032usize.checked_add(n))
        else {
            continue;
        };
        let Some(crc_end) = count.checked_mul(4).and_then(|n| names_end.checked_add(n)) else {
            continue;
        };
        let Some(offsets_end) = count.checked_mul(4).and_then(|n| crc_end.checked_add(n)) else {
            continue;
        };
        if offsets_end > bytes.len() {
            continue;
        }
        let large_offsets = bytes[crc_end..offsets_end]
            .chunks_exact(4)
            .filter(|chunk| chunk[0] & 0x80 != 0)
            .count();
        let Some(expected_len) = large_offsets
            .checked_mul(8)
            .and_then(|n| offsets_end.checked_add(n))
            .and_then(|n| n.checked_add(hash_len * 2))
        else {
            continue;
        };
        if bytes.len() != expected_len {
            continue;
        }
        let mut oids = Vec::with_capacity(count);
        for chunk in bytes[1032..names_end].chunks_exact(hash_len) {
            oids.push(hex::encode(chunk));
        }
        return Some(oids);
    }
    None
}

fn read_pack_index_oids(cwd: &Path, path: &Path) -> Result<Vec<String>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("cannot read pack index {}", path.display()))?;
    let mut oids = if let Some(oids) = parse_pack_index_v2(&bytes) {
        oids
    } else {
        let stdout = gitio::git_piped(cwd, &["show-index"], &bytes)
            .with_context(|| format!("cannot inspect pack index {}", path.display()))?;
        let stdout = String::from_utf8_lossy(&stdout);
        stdout
            .lines()
            .map(|line| {
                line.split_whitespace()
                    .nth(1)
                    .map(str::to_string)
                    .context("malformed git show-index output")
            })
            .collect::<Result<Vec<_>>>()?
    };
    oids.sort();
    Ok(oids)
}

fn cached_pack_index_oids(
    cwd: &Path,
    path: &Path,
    stamp: &PackIndexStamp,
) -> Result<std::sync::Arc<Vec<String>>> {
    let cache = PACK_INDEX_CACHE.get_or_init(Default::default);
    let key = (path.to_path_buf(), stamp.clone());
    if let Some(oids) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(std::sync::Arc::clone(oids));
    }
    let oids = std::sync::Arc::new(read_pack_index_oids(cwd, path)?);
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(key, std::sync::Arc::clone(&oids));
    Ok(oids)
}

fn in_before_odb(before: &OdbSnapshot, oid: &str) -> bool {
    before.loose.contains(oid)
        || before.packs.values().any(|(_, oids)| {
            oids.binary_search_by(|entry| entry.as_str().cmp(oid))
                .is_ok()
        })
}

fn diff_odb(cwd: &Path, before: &OdbSnapshot, after: &OdbSnapshot) -> Result<Vec<ObjectEffect>> {
    let mut new_oids: BTreeSet<String> = after
        .loose
        .difference(&before.loose)
        .filter(|oid| !in_before_odb(before, oid))
        .cloned()
        .collect();
    for (path, (stamp, oids)) in &after.packs {
        if before.packs.get(path).map(|(prior, _)| prior) == Some(stamp) {
            continue;
        }
        for oid in oids.iter() {
            if !in_before_odb(before, oid) {
                new_oids.insert(oid.clone());
            }
        }
    }
    if new_oids.is_empty() {
        return Ok(Vec::new());
    }
    gitio::close_object_readers();
    let mut effects = Vec::with_capacity(new_oids.len());
    for oid in new_oids {
        if let Some(kind) = gitio::object_type(cwd, &oid)? {
            effects.push(ObjectEffect { oid, kind });
        }
    }
    Ok(effects)
}

fn observe<T>(
    errors: &mut Vec<String>,
    label: &str,
    read: impl FnOnce() -> Result<T>,
) -> Option<T> {
    match read() {
        Ok(value) => Some(value),
        Err(error) => {
            errors.push(format!("cannot observe {label}: {error:#}"));
            None
        }
    }
}

pub(super) fn observation(ctx: &Ctx, change: Option<&str>, checkout: Option<&Path>) -> Observation {
    let mut observed = Observation::default();
    observed.refs = observe(&mut observed.errors, "Git refs", || {
        let output = gitio::git(
            &ctx.cwd,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )?;
        output
            .lines()
            .map(|line| {
                let (name, oid) = line.split_once(' ').context("malformed ref observation")?;
                Ok((name.to_string(), oid.to_string()))
            })
            .collect()
    });
    observed.odb = observe(&mut observed.errors, "Git objects", || {
        observe_odb(&ctx.cwd)
    });
    observed.worktrees = observe(&mut observed.errors, "Git checkouts", || {
        Ok(gitio::worktree_inventory(&ctx.cwd)?
            .into_iter()
            .map(|entry| (entry.path, entry.branch))
            .collect())
    });
    if let Some(checkout) = checkout {
        if observed.worktrees.as_ref().is_some_and(|entries| {
            entries
                .keys()
                .any(|path| config::resolved(path) == config::resolved(checkout))
        }) {
            observed.owner = observe(&mut observed.errors, "checkout owner record", || {
                let path = gitio::worktree_admin_dir(checkout)?.join("arc-owner");
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        let value: serde_json::Value = serde_json::from_slice(&bytes)
                            .with_context(|| {
                                format!("malformed owner record {}", path.display())
                            })?;
                        Ok(Some(OwnerRecord {
                            path,
                            change_id: value["change_id"]
                                .as_str()
                                .context("owner lacks change")?
                                .into(),
                            token: value["token"].as_str().context("owner lacks token")?.into(),
                        }))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error)
                        .with_context(|| format!("cannot inspect owner record {}", path.display())),
                }
            });
            observed.allocation =
                observe(&mut observed.errors, "checkout allocation recovery", || {
                    Allocation::load(checkout)
                })
                .flatten();
        } else {
            observed.owner = Some(None);
        }
    }
    // An uninitialized Arc store has no event or rewrite effects to observe.
    let root = observe(&mut observed.errors, "ledger location", || {
        Store::resolve_root(&ctx.cwd)
    });
    if let Some(root) = root {
        let repository_id = observe(&mut observed.errors, "receiver identity", || {
            Store::repository_id_at(&root)
        });
        match repository_id {
            Some(Some(_)) => {
                if let Some(store) = observe(&mut observed.errors, "ledger", || {
                    Store::discover_for_reading(&ctx.cwd)
                }) {
                    observed.events = observe(&mut observed.errors, "ledger events", || {
                        super::accept::event_ids(&store, change)
                    });
                    observed.intent = observe(&mut observed.errors, "rewrite intent", || {
                        store.rewrite_intent()
                    })
                    .flatten();
                }
            }
            Some(None) => {
                observed.events = Some(BTreeSet::new());
            }
            None => {}
        }
    }
    observed
}

pub(super) fn effects(
    ctx: &Ctx,
    before: &Observation,
    mut after: Observation,
    argv: &[String],
) -> (Effects, Vec<String>) {
    let mut effects = Effects::default();
    if let (Some(before), Some(after)) = (&before.refs, &after.refs) {
        for name in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
            if before.get(name) != after.get(name) {
                effects.refs.push(RefEffect {
                    name: name.clone(),
                    before: before.get(name).cloned(),
                    after: after.get(name).cloned(),
                });
            }
        }
    }
    if let (Some(before), Some(after_odb)) = (&before.odb, &after.odb) {
        if let Some(objects) = observe(&mut after.errors, "Git objects", || {
            diff_odb(&ctx.cwd, before, after_odb)
        }) {
            effects.objects = objects;
        }
    }
    if let (Some(before), Some(after)) = (&before.worktrees, &after.worktrees) {
        effects.worktrees_added = after
            .iter()
            .filter(|(path, _)| !before.contains_key(*path))
            .map(|(path, branch)| CheckoutEffect {
                path: path.clone(),
                branch: branch.clone(),
            })
            .collect();
        effects.worktrees_removed = before
            .iter()
            .filter(|(path, _)| !after.contains_key(*path))
            .map(|(path, branch)| CheckoutEffect {
                path: path.clone(),
                branch: branch.clone(),
            })
            .collect();
    }
    let event_ids = match (&before.events, &after.events) {
        (Some(before), Some(after)) => after.difference(before).cloned().collect(),
        _ => Vec::new(),
    };
    if let (Some(before), Some(Some(after_owner))) = (&before.owner, &after.owner) {
        if before.as_ref() != Some(after_owner) {
            effects.owner_records.push(after_owner.clone());
        }
    }
    if let Some(allocation) = after.allocation {
        let binding_event_id = observe(&mut after.errors, "local checkout binding", || {
            let store = Store::discover_for_reading(&ctx.cwd)?;
            Ok(store.load_events(&allocation.change_id)?.into_iter().rev().find(|event| event.repository_id == allocation.repository_id && matches!(&event.payload, Payload::ChangeCheckoutBound { worktree, worktree_owner_token, worktree_created: true, .. } if config::resolved(Path::new(worktree)) == allocation.worktree && worktree_owner_token.as_deref() == Some(&allocation.owner_token))).map(|event| event.event_id))
        }).flatten();
        effects.pending_binding = Some(PendingBinding {
            allocation,
            binding_event_id,
        });
    }
    if let Some(intent) = after.intent {
        let store = observe(&mut after.errors, "pending rewrite ledger", || {
            Store::discover_for_reading(&ctx.cwd)
        });
        if let Some(store) = store {
            let recorded_event_id =
                observe(&mut after.errors, "pending rewrite publication", || {
                    rewrite::recorded_as(&store, &intent)
                })
                .flatten();
            let ref_states = intent
                .refs
                .keys()
                .chain(intent.retained.keys())
                .map(|name| {
                    (
                        name.clone(),
                        after.refs.as_ref().and_then(|refs| refs.get(name).cloned()),
                    )
                })
                .collect();
            let continuation_argv =
                if argv.starts_with(&["arc".into(), "rewrite".into(), "sign".into()]) {
                    argv.to_vec()
                } else {
                    vec!["arc".into(), "rewrite".into(), "sign".into()]
                };
            let cwd = after
                .worktrees
                .as_ref()
                .and_then(|checkouts| {
                    checkouts
                        .iter()
                        .find(|(_, branch)| branch.as_deref() == Some(&intent.branch))
                        .map(|(path, _)| path.clone())
                })
                .unwrap_or_else(|| ctx.cwd.clone());
            effects.pending_rewrite = Some(PendingRewrite {
                path: store.rewrite_intent_path(),
                intent,
                ref_states,
                recorded_event_id,
                continuation: Invocation {
                    argv: continuation_argv,
                    cwd,
                },
            });
        }
    }
    effects.observation_errors = after.errors;
    (effects, event_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo(root: &Path) {
        std::fs::create_dir_all(root).unwrap();
        gitio::git(root, &["init", "-b", "master"]).unwrap();
        gitio::git(root, &["config", "user.name", "Alice"]).unwrap();
        gitio::git(root, &["config", "user.email", "alice@arc-fixture.dev"]).unwrap();
        gitio::git(root, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(root.join("seed.txt"), "seed\n").unwrap();
        gitio::git(root, &["add", "seed.txt"]).unwrap();
        gitio::git(root, &["commit", "-m", "seed"]).unwrap();
    }

    #[test]
    fn odb_snapshot_detects_new_loose_objects_and_ignores_existing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        init_repo(&root);

        let before = observe_odb(&root).unwrap();
        let noop = observe_odb(&root).unwrap();
        assert!(diff_odb(&root, &before, &noop).unwrap().is_empty());

        let blob_path = dir.path().join("extra.txt");
        std::fs::write(&blob_path, "extra payload\n").unwrap();
        let blob_oid =
            gitio::git(&root, &["hash-object", "-w", blob_path.to_str().unwrap()]).unwrap();
        let after = observe_odb(&root).unwrap();
        let added = diff_odb(&root, &before, &after).unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].oid, blob_oid);
        assert_eq!(added[0].kind, "blob");
    }

    #[test]
    fn odb_snapshot_detects_new_packfile_objects_and_ignores_repacked_existing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        init_repo(&root);

        // Repacking existing loose objects creates a packfile with no new OIDs.
        let before_repack = observe_odb(&root).unwrap();
        gitio::git(&root, &["repack", "-ad"]).unwrap();
        let after_repack = observe_odb(&root).unwrap();
        assert!(!after_repack.packs.is_empty());
        assert!(
            diff_odb(&root, &before_repack, &after_repack)
                .unwrap()
                .is_empty(),
            "repacking existing loose objects must not report new objects"
        );

        // Adding a new commit and packing it into an additional packfile reports
        // only the newly added objects (excluding the unchanged earlier pack).
        let before_new = after_repack;
        std::fs::write(root.join("new.txt"), "packed new content\n").unwrap();
        gitio::git(&root, &["add", "new.txt"]).unwrap();
        gitio::git(&root, &["commit", "-m", "new packed commit"]).unwrap();
        let new_commit = gitio::head(&root).unwrap();
        gitio::git(&root, &["repack", "-d"]).unwrap();
        let after_new = observe_odb(&root).unwrap();
        let added = diff_odb(&root, &before_new, &after_new).unwrap();
        assert!(
            added
                .iter()
                .any(|obj| obj.oid == new_commit && obj.kind == "commit"),
            "new packed commit {new_commit} missing from diff"
        );
        // Existing objects from the first pack must not appear.
        let seed_commit = gitio::git(&root, &["rev-parse", "HEAD~1"]).unwrap();
        assert!(
            !added.iter().any(|obj| obj.oid == seed_commit),
            "pre-existing packed commit {seed_commit} must not be reported"
        );
    }

    #[test]
    fn odb_snapshot_handles_pack_consolidation_when_old_pack_is_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        init_repo(&root);
        gitio::git(&root, &["repack", "-ad"]).unwrap();

        std::fs::write(root.join("second.txt"), "second pack\n").unwrap();
        gitio::git(&root, &["add", "second.txt"]).unwrap();
        gitio::git(&root, &["commit", "-m", "second"]).unwrap();
        gitio::git(&root, &["repack", "-d"]).unwrap();

        let before = observe_odb(&root).unwrap();
        assert_eq!(before.packs.len(), 2);

        // Consolidate both packs into a single replacement packfile, unlinking
        // the prior pack indices.
        gitio::git(&root, &["repack", "-ad"]).unwrap();
        let after = observe_odb(&root).unwrap();
        assert_eq!(after.packs.len(), 1);
        assert!(
            before.packs.keys().any(|old| !old.exists()),
            "consolidation must unlink prior pack index files"
        );
        assert!(
            diff_odb(&root, &before, &after).unwrap().is_empty(),
            "consolidating existing packfiles must report zero new objects"
        );
    }

    #[test]
    fn odb_snapshot_ignores_loose_copy_of_already_packed_object() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        init_repo(&root);

        let seed_blob = gitio::git(&root, &["rev-parse", "HEAD:seed.txt"]).unwrap();
        let loose_path = objects_directory(&root)
            .unwrap()
            .join(&seed_blob[..2])
            .join(&seed_blob[2..]);
        let raw_loose = std::fs::read(&loose_path).unwrap();

        gitio::git(&root, &["repack", "-ad"]).unwrap();
        assert!(!loose_path.exists());

        let before = observe_odb(&root).unwrap();
        assert!(!before.loose.contains(&seed_blob));

        std::fs::create_dir_all(loose_path.parent().unwrap()).unwrap();
        std::fs::write(&loose_path, &raw_loose).unwrap();

        let after = observe_odb(&root).unwrap();
        assert!(after.loose.contains(&seed_blob));
        assert!(
            diff_odb(&root, &before, &after).unwrap().is_empty(),
            "writing a loose copy of an already-packed object must report zero new objects"
        );
    }

    #[test]
    fn odb_snapshot_counts_no_object_of_an_index_without_its_pack() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        init_repo(&root);
        let blob = gitio::git(&root, &["rev-parse", "HEAD:seed.txt"]).unwrap();
        let objects = objects_directory(&root).unwrap();
        let loose = objects.join(&blob[..2]).join(&blob[2..]);
        let raw = std::fs::read(&loose).unwrap();
        gitio::git(&root, &["repack", "-ad"]).unwrap();
        for entry in std::fs::read_dir(objects.join("pack")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "pack") {
                std::fs::remove_file(path).unwrap();
            }
        }

        let before = observe_odb(&root).unwrap();
        assert!(before.packs.is_empty());
        std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
        std::fs::write(&loose, &raw).unwrap();
        let after = observe_odb(&root).unwrap();
        let effects = diff_odb(&root, &before, &after).unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].oid, blob);
    }

    #[test]
    fn objects_directory_stays_confined_to_resolved_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        init_repo(&root);

        let expected = gitio::common_dir(&root).unwrap().join("objects");
        assert_eq!(objects_directory(&root).unwrap(), expected);

        let linked = dir.path().join("linked");
        let head = gitio::head(&root).unwrap();
        gitio::add_worktree_new_branch(&root, &linked, "side", &head).unwrap();
        assert_eq!(objects_directory(&linked).unwrap(), expected);
    }
}
