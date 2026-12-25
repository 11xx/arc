use super::*;

/// Separates a journal directory from an artifact filename in a qualified
/// artifact reference.
pub(crate) const REFERENCE_SEPARATOR: &str = "::";

/// Where a journal artifact reference resolves.
///
/// A reference is a bare filename, resolved in the current project's journal,
/// or `<journal-dir>::<file>`, resolved in the journal at the absolute
/// directory `<journal-dir>` — the path `arc journal dir` prints in the
/// project that owns it. Every surface that names an artifact for promotion or
/// framing resolves through here, and records the reference as it was given,
/// so every later reader resolves it the same way.
pub(crate) struct ArtifactLocation {
    /// The hot directory of the journal the reference names.
    pub(crate) hot: PathBuf,
    /// The artifact's filename inside that journal, never a path.
    pub(crate) file: String,
    /// Whether `hot` is another project's journal. A foreign journal is read
    /// and recorded against, never bound to this project.
    pub(crate) foreign: bool,
}

/// The journal directory and filename of a qualified reference, or `None`
/// for a bare filename. Only an absolute directory qualifies, so the
/// `<project>::<file>` form `--decision` takes is never read as one.
pub(crate) fn split_qualified(reference: &str) -> Option<(&str, &str)> {
    let (dir, file) = reference.rsplit_once(REFERENCE_SEPARATOR)?;
    Path::new(dir).is_absolute().then_some((dir, file))
}

/// Separates an artifact filename from the entry it names in an address.
pub(super) const ENTRY_SEPARATOR: char = '#';

/// Each entry ID prefix and the kind of entry it names.
pub(super) const ENTRY_ID_KINDS: [(&str, &str); 6] = [
    ("pos-", "position"),
    ("evd-", "evidence"),
    ("q-", "question"),
    ("cp-", "checkpoint"),
    ("cor-", "correction"),
    ("ret-", "retraction"),
];

/// The kind of entry an ID names, when the value is one: a known prefix and a
/// lowercase ULID. Nothing shaped like an ID is ever read as a topic.
pub(super) fn entry_id_kind(value: &str) -> Option<&'static str> {
    ENTRY_ID_KINDS.iter().find_map(|(prefix, kind)| {
        let ulid = value.strip_prefix(prefix)?;
        (ulid.len() == 26
            && ulid
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()))
        .then_some(*kind)
    })
}

/// The journal a read address names.
pub(super) enum AddressJournal {
    /// The journal of the project the command runs in.
    Own,
    /// The journal at an absolute hot directory.
    Dir(PathBuf),
    /// The journal of a registered project, by slug or label.
    Project(String),
}

/// What `journal show` reads: `[<journal-dir>::|<project>::]<entry-id>` for
/// an entry, `[<journal-dir>::|<project>::]<file>` for an artifact. An entry ID
/// is unique within its journal; `<file>#<entry-id>` also names one, checked
/// against the artifact that records it.
///
/// A `<project>::` qualifier is a read convenience. A recorded reference names
/// the journal directory, since a project label can stop resolving or come to
/// match several projects.
pub(super) struct JournalAddress {
    pub(super) journal: AddressJournal,
    pub(super) file: Option<String>,
    pub(super) entry: Option<String>,
}

impl JournalAddress {
    /// The address `raw` spells, or `None` for an unqualified argument that is
    /// neither an artifact filename nor an entry ID, which is a topic.
    pub(super) fn parse(raw: &str) -> Result<Option<Self>> {
        let (journal, rest) = match raw.rsplit_once(REFERENCE_SEPARATOR) {
            None => (AddressJournal::Own, raw),
            Some((qualifier, rest)) => {
                let journal = if Path::new(qualifier).is_absolute() {
                    AddressJournal::Dir(PathBuf::from(qualifier))
                } else if qualifier.is_empty() || qualifier.contains(['/', '\\']) {
                    bail!(
                        "{qualifier:?} in {raw} is neither an absolute journal directory \
                         nor a registered project"
                    );
                } else {
                    AddressJournal::Project(qualifier.to_string())
                };
                (journal, rest)
            }
        };
        let (file, entry) = match rest.split_once(ENTRY_SEPARATOR) {
            Some((file, entry)) => (Some(file), Some(entry)),
            None if entry_id_kind(rest).is_some() => (None, Some(rest)),
            None => (Some(rest), None),
        };
        if let Some(entry) = entry.filter(|entry| entry_id_kind(entry).is_none()) {
            bail!(
                "{entry:?} in {raw} is not an entry ID: pos-, evd-, q-, cp-, cor- or ret- \
                 followed by its ULID"
            );
        }
        if let Some(file) = file.filter(|file| parse_artifact_name(file).is_none()) {
            if matches!(journal, AddressJournal::Own) && entry.is_none() {
                return Ok(None);
            }
            bail!(
                "{file:?} in {raw} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)"
            );
        }
        Ok(Some(Self {
            journal,
            file: file.map(str::to_string),
            entry: entry.map(str::to_string),
        }))
    }

    /// The qualifier as spelled, with its separator, or empty for this
    /// project's journal.
    pub(super) fn prefix(&self) -> String {
        match &self.journal {
            AddressJournal::Own => String::new(),
            AddressJournal::Dir(dir) => format!("{}{REFERENCE_SEPARATOR}", dir.display()),
            AddressJournal::Project(name) => format!("{name}{REFERENCE_SEPARATOR}"),
        }
    }

    /// The hot directory of the journal the address names, and whether it is
    /// another project's.
    pub(super) fn locate(&self, ctx: &Ctx) -> Result<(PathBuf, bool)> {
        self.locate_from(resolve_dir(&ctx.cwd))
    }

    /// [`Self::locate`] given `own`, the journal the command runs in, as
    /// resolved once by a caller locating many addresses.
    pub(super) fn locate_from(&self, own: Result<PathBuf>) -> Result<(PathBuf, bool)> {
        let hot = match &self.journal {
            AddressJournal::Own => return Ok((own?, false)),
            AddressJournal::Dir(dir) => {
                if !dir.is_dir() || !looks_like_a_journal(dir).unwrap_or(false) {
                    bail!(
                        "{} is not a journal directory; name the path `arc journal dir` \
                         prints in the project that owns it",
                        dir.display()
                    );
                }
                dir.clone()
            }
            AddressJournal::Project(name) => registered_project(name)?.journal_dir,
        };
        let foreign = own.ok().map(|own| canonical_dir(&own)) != Some(canonical_dir(&hot));
        Ok((hot, foreign))
    }
}

/// The registered project a `<project>::` qualifier names, matched by slug or
/// label.
pub(crate) fn registered_project(prefix: &str) -> Result<crate::registry::Project> {
    let cfg = config::load()?;
    registered_project_in(&crate::registry::journal_projects(&cfg)?, prefix).cloned()
}

/// [`registered_project`] among `projects`, the registry as already read.
pub(super) fn registered_project_in<'p>(
    projects: &'p [crate::registry::Project],
    prefix: &str,
) -> Result<&'p crate::registry::Project> {
    let matches: Vec<_> = projects
        .iter()
        .filter(|project| project.slug == prefix || project.label() == prefix)
        .collect();
    match matches.len() {
        0 => bail!("no registered project matched {prefix:?} by slug or label"),
        1 => Ok(matches[0]),
        _ => bail!(
            "project prefix {prefix:?} matched multiple registered projects: {}",
            matches
                .iter()
                .map(|project| format!("{} ({})", project.slug, project.label()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The address prefix a row in a cross-project view names `journal_dir` by:
/// the project's label when it resolves to exactly that journal, otherwise the
/// directory itself.
pub(crate) fn project_address_prefix(
    projects: &[crate::registry::Project],
    journal_dir: &Path,
) -> String {
    let journal_dir = canonical_dir(journal_dir);
    let label = projects
        .iter()
        .find(|project| canonical_dir(&project.journal_dir) == journal_dir)
        .map(crate::registry::Project::label);
    let unique = label.as_deref().filter(|label| {
        projects
            .iter()
            .filter(|project| project.slug == *label || project.label() == *label)
            .count()
            == 1
    });
    match unique {
        Some(label) => format!("{label}{REFERENCE_SEPARATOR}"),
        None => format!("{}{REFERENCE_SEPARATOR}", journal_dir.display()),
    }
}

/// The event that recorded the entry `id`: its first, so a question's
/// recording rather than an answer to it.
pub(super) fn recorded_entry<'a>(events: &'a [JournalEvent], id: &str) -> Option<&'a JournalEvent> {
    events.iter().filter(|event| event.known()).find(|event| {
        event
            .entry_identity()
            .is_some_and(|(_, recorded)| recorded == id)
    })
}

/// The ID token after an entry heading's label, empty when it names none, or
/// `None` for a line that opens no entry.
pub(super) fn entry_heading_token(line: &str) -> Option<&str> {
    let line = markdown_syntax_line(line)?;
    [
        "### Position",
        "### Evidence",
        "### Question",
        "### Answer",
        "### Correction",
        "### Retraction",
        "### Work checkpoint",
    ]
    .iter()
    .find_map(|label| {
        let rest = line.strip_prefix(label)?;
        (rest.is_empty() || rest.starts_with(char::is_whitespace))
            .then(|| rest.split_whitespace().next().unwrap_or(""))
    })
}

/// The sections of `body` the entry `id` heads, in body order, each from its
/// heading line to the next entry heading. A question's answers share its ID
/// and follow it. Quoted headings are prose, as [`artifact_entry_blocks`]
/// reads them.
pub(super) fn entry_sections<'a>(
    body: &'a str,
    events: &[JournalEvent],
    filename: &str,
    id: &str,
) -> Vec<&'a str> {
    let mut sections = Vec::new();
    let mut open = None;
    let mut scan = EntryScan::default();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if quoted_entry_line(line, &mut scan, events, filename) {
            continue;
        }
        let Some(token) = entry_heading_token(line) else {
            continue;
        };
        if let Some(from) = open.take() {
            sections.push(body[from..start].trim_end());
        }
        if token == id {
            open = Some(start);
        }
    }
    if let Some(from) = open {
        sections.push(body[from..].trim_end());
    }
    sections
}

/// Every known journal other than `own` that records the entry `id`.
pub(super) fn journals_recording(own: &Path, id: &str) -> Result<Vec<PathBuf>> {
    let journals = config::load().and_then(|cfg| crate::registry::known_journals(&cfg))?;
    let own = canonical_dir(own);
    Ok(journals
        .into_iter()
        .map(|(_, dir)| canonical_dir(&dir))
        .filter(|dir| *dir != own)
        .filter(|dir| {
            read_events(dir)
                .ok()
                .is_some_and(|events| recorded_entry(&events, id).is_some())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// The refusal for an entry ID the journal at `hot` does not record. A bare ID
/// is named in the qualified form of each other known journal that records
/// it; a qualified one named its journal and is refused there alone.
pub(super) fn missing_entry(hot: &Path, qualified: bool, id: &str) -> anyhow::Error {
    let refusal = format!(
        "no entry {id} is recorded in the journal at {}",
        hot.display()
    );
    if qualified {
        return anyhow::anyhow!(refusal);
    }
    match journals_recording(hot, id) {
        Err(error) => anyhow::anyhow!("{refusal}; {}", unsearched(&error)),
        Ok(holders) if holders.is_empty() => anyhow::anyhow!(
            "{refusal}; an entry in another project's journal is named \
             <project>::{id} or <journal-dir>::{id}"
        ),
        Ok(holders) => {
            let projects = config::load()
                .and_then(|cfg| crate::registry::projects(&cfg))
                .unwrap_or_default();
            anyhow::anyhow!(
                "{refusal}; another project's journal records it: {}",
                holders
                    .iter()
                    .map(|dir| format!("{}{id}", project_address_prefix(&projects, dir)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

/// Resolve a reference to the journal that holds it. A bare reference must
/// be a filename, not a path; a qualified one must name a directory that is a
/// journal and a filename that is an artifact name. Whether the file exists
/// is each caller's question, since some accept the cold archive and some do
/// not; [`missing_artifact`] is the refusal when it does not.
pub(crate) fn locate_artifact(ctx: &Ctx, reference: &str) -> Result<ArtifactLocation> {
    let Some((dir, file)) = split_qualified(reference) else {
        if reference.contains(['/', '\\']) {
            let spelled = reference_for_path(&ctx.cwd, reference);
            return Err(path_refusal(reference, spelled.as_deref()));
        }
        return Ok(ArtifactLocation {
            hot: resolve_dir(&ctx.cwd)?,
            file: reference.to_string(),
            foreign: false,
        });
    };
    if file.contains(['/', '\\']) || parse_artifact_name(file).is_none() {
        bail!(
            "{file:?} in {reference} is not a journal artifact name \
             (<timestamp>-<topic>-<kind>.md)"
        );
    }
    let hot = PathBuf::from(dir);
    if !hot.is_dir() || !looks_like_a_journal(&hot).unwrap_or(false) {
        bail!(
            "{} is not a journal directory (named by {reference}); name the path \
             `arc journal dir` prints in the project that owns {file}",
            hot.display()
        );
    }
    let canonical = |path: &Path| std::fs::canonicalize(path).ok();
    let own = resolve_dir(&ctx.cwd).ok();
    let foreign = own.as_deref().and_then(canonical) != canonical(&hot);
    Ok(ArtifactLocation {
        hot,
        file: file.to_string(),
        foreign,
    })
}

/// The reference a path to a journal artifact's file spells: the filename in
/// this project's journal, `<journal-dir>::<file>` in another project's, the
/// hot directory as it resolves on disk. A path into a cold archive names the
/// hot journal it belongs to. `None` when the path is no artifact file of a
/// journal.
pub(crate) fn reference_for_path(cwd: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let name = absolute.file_name()?.to_str()?.to_string();
    parse_artifact_name(&name)?;
    let parent = canonical_dir(absolute.parent()?);
    let own = resolve_dir(cwd).ok().map(|hot| canonical_dir(&hot));
    if let Some(own) = own {
        if own == parent || canonical_dir(&archive_dir(&own)) == parent {
            return Some(name);
        }
    }
    let hot = archived_from(&parent).unwrap_or(parent);
    if !hot.is_dir() || !looks_like_a_journal(&hot).unwrap_or(false) {
        return None;
    }
    Some(format!("{}{REFERENCE_SEPARATOR}{name}", hot.to_str()?))
}

pub(super) fn canonical_dir(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// The hot journal a cold archive directory belongs to, when `dir` is one.
pub(super) fn archived_from(dir: &Path) -> Option<PathBuf> {
    let hot = PathBuf::from(dir.to_str()?.strip_suffix("-archive")?);
    (archive_dir(&hot) == dir && hot.is_dir()).then_some(hot)
}

/// The refusal for a path given where a journal reference belongs, naming the
/// reference that resolves when the path is a journal artifact's file.
pub(super) fn path_refusal(path: &str, spelled: Option<&str>) -> anyhow::Error {
    match spelled {
        Some(spelled) => anyhow::anyhow!(
            "a journal reference names an artifact, not a path; name {path} as {spelled}"
        ),
        None => anyhow::anyhow!(
            "a journal reference is an artifact filename in this project's journal, or \
             <journal-dir>::<file> in another project's, not a path: {path}"
        ),
    }
}

/// The refusal for a reference that resolves to no artifact in `searched`. A
/// filename this project's journal does not hold is named in the
/// `<journal-dir>::<file>` form of each other known journal that holds it, or,
/// when none does, the qualified form is named.
pub(crate) fn missing_artifact(location: &ArtifactLocation, searched: &str) -> anyhow::Error {
    if let Some(refusal) = relocated_refusal(&location.hot, &location.file) {
        return refusal;
    }
    if location.foreign {
        return anyhow::anyhow!("no such artifact {} in {searched}", location.file);
    }
    artifact_refusal(
        &location.file,
        searched,
        journals_holding(&location.hot, &location.file),
    )
}

pub(super) fn artifact_refusal(
    file: &str,
    searched: &str,
    holders: Result<Vec<PathBuf>>,
) -> anyhow::Error {
    let refusal = format!("no such artifact {file} in {searched}");
    match holders {
        Err(error) => anyhow::anyhow!("{refusal}; {}", unsearched(&error)),
        Ok(holders) if holders.is_empty() => anyhow::anyhow!(
            "{refusal}; an artifact in another project's journal is named \
             <journal-dir>::{file}"
        ),
        Ok(holders) => {
            let qualified = holders
                .iter()
                .map(|dir| format!("{}{REFERENCE_SEPARATOR}{file}", dir.display()))
                .collect::<Vec<_>>();
            anyhow::anyhow!(
                "{refusal}; another project's journal holds it: {}",
                qualified.join(", ")
            )
        }
    }
}

/// The refusal for a journal write naming a bare filename this project's
/// journal at `own` does not hold. Only the owning project writes to what its
/// journal holds, so each other known journal holding the filename is named
/// with its project, as the place the write runs from.
pub(super) fn missing_write_target(own: &Path, file: &str) -> anyhow::Error {
    if let Some(refusal) = relocated_refusal(own, file) {
        return refusal;
    }
    write_target_refusal(own, file, journals_holding(own, file))
}

/// The refusal for an artifact this journal relocated: where it went, when,
/// and why.
pub(super) fn relocated_refusal(hot: &Path, file: &str) -> Option<anyhow::Error> {
    let events = read_events(hot).ok()?;
    let tombstone = relocation(&events, file)?;
    Some(anyhow::anyhow!(
        "{file} was relocated out of this journal to {} at {}: {}",
        tombstone.storage_destination.as_deref().unwrap_or_default(),
        tombstone.ts,
        tombstone.note.as_deref().unwrap_or_default()
    ))
}

pub(super) fn write_target_refusal(
    own: &Path,
    file: &str,
    holders: Result<Vec<PathBuf>>,
) -> anyhow::Error {
    let refusal = format!("no such artifact {file} in {}", own.display());
    let holders = match holders {
        Ok(holders) => holders,
        Err(error) => return anyhow::anyhow!("{refusal}; {}", unsearched(&error)),
    };
    if holders.is_empty() {
        return anyhow::anyhow!(refusal);
    }
    let owners = holders
        .iter()
        .map(|dir| format!("{}{}", dir.display(), project_of(dir)))
        .collect::<Vec<_>>();
    let owners = owners.join(", ");
    anyhow::anyhow!(
        "{refusal}; another project's journal holds it: {owners}; a journal write runs from the project that owns it, with the bare filename"
    )
}

/// What a refusal says when the other known journals could not be listed, so
/// an absent owner is not read as no owner.
pub(super) fn unsearched(error: &anyhow::Error) -> String {
    format!("other projects' journals were not searched: {error:#}")
}

/// Each known journal other than `own` whose hot directory or cold archive
/// holds `file`, canonical and in order; or why the known journals could not
/// be listed.
pub(super) fn journals_holding(own: &Path, file: &str) -> Result<Vec<PathBuf>> {
    let journals = config::load().and_then(|cfg| crate::registry::known_journals(&cfg))?;
    let own = canonical_dir(own);
    Ok(journals
        .into_iter()
        .map(|(_, dir)| canonical_dir(&dir))
        .filter(|dir| *dir != own && artifact_body_path(dir, file).is_some())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// ` (project <anchor>)` for a journal that recorded the project it belongs
/// to, or nothing when it recorded none.
pub(super) fn project_of(dir: &Path) -> String {
    recorded_anchor(dir)
        .ok()
        .flatten()
        .map(|anchor| format!(" (project {anchor})"))
        .unwrap_or_default()
}

/// Refuse a journal write that would change the disposition of an artifact
/// another project's journal holds. Only the owning project consumes,
/// archives, or transitions what its journal holds.
pub(super) fn refuse_foreign_write(reference: &str) -> Result<()> {
    let Some((dir, file)) = split_qualified(reference) else {
        return Ok(());
    };
    let owner = project_of(Path::new(dir));
    bail!(
        "{file} belongs to the journal at {dir}{owner}; a journal write that changes an \
         artifact's disposition runs from the project that owns it, with the bare filename"
    )
}

/// Read one artifact's raw body from the hot journal dir, then the cold
/// archive. For callers that thread an artifact's content elsewhere — `show`
/// prints it, `begin --from-journal` seeds a brief from it. Rejects path
/// separators so the argument stays a filename inside the journal dir, or a
/// `<journal-dir>::<file>` reference.
pub(crate) fn open_finding_home(ctx: &Ctx, reference: &str) -> Result<String> {
    let location = locate_artifact(ctx, reference)?;
    let ArtifactLocation { hot, file, foreign } = location;
    anyhow::ensure!(
        parse_artifact_name(&file)
            .is_some_and(|(_, _, kind)| matches!(kind.as_str(), "todo" | "feature-request")),
        "deferral home {reference:?} must be a todo or feature request"
    );
    let events = read_events(&hot)?;
    anyhow::ensure!(
        hot.join(&file)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
            && !pending_transition(&hot, &events, &file)
            && !is_consumed(&events, &file)
            && !pins::is_pinned(&events, &file),
        "deferral home {reference:?} must be available in journal open"
    );
    Ok(if foreign {
        format!("{}::{file}", hot.display())
    } else {
        file
    })
}

pub fn read_artifact_body(ctx: &Ctx, reference: &str) -> Result<String> {
    read_located_body(&locate_artifact(ctx, reference)?)
}

pub(super) fn read_located_body(location: &ArtifactLocation) -> Result<String> {
    read_located_body_in(location, &read_events(&location.hot)?)
}

/// [`read_located_body`] against `events`, the hot journal's log already
/// read.
pub(super) fn read_located_body_in(
    location: &ArtifactLocation,
    events: &[JournalEvent],
) -> Result<String> {
    let (hot, filename) = (&location.hot, location.file.as_str());
    if series::bare_artifact_kind(filename).is_none() {
        bail!("{filename:?} is not a bare journal artifact filename");
    }
    ensure_storage_settled(hot, events, filename)?;
    for cold in [false, true] {
        let result = match workbench::open_journal_file(hot, cold, filename) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue
            }
            opened => opened,
        };
        return result
            .and_then(|file| Ok(std::io::read_to_string(file)?))
            .with_context(|| {
                let dir = if cold { archive_dir(hot) } else { hot.clone() };
                format!("cannot read {}", dir.join(filename).display())
            });
    }
    Err(missing_artifact(
        location,
        &format!("{} or its cold archive", hot.display()),
    ))
}

/// Resolve a journal artifact reference into the reference a patchset
/// records: the reference as given, `sha256:` over the body read now, and
/// where the link came from.
///
/// The name must be an artifact filename and must resolve in the hot journal
/// or its cold archive, so a recorded link always names something that
/// existed when it was recorded. Retention is a separate question; arc
/// records the identifier and never promises the file survives.
pub fn artifact_reference(
    ctx: &Ctx,
    reference: &str,
    via: JournalRefVia,
) -> Result<JournalArtifactRef> {
    Ok(JournalArtifactRef {
        file: reference.to_string(),
        digest: artifact_digest(ctx, reference)?,
        via: Some(via),
    })
}

/// `sha256:` over a journal artifact's body read now, from the hot journal or
/// its cold archive of the journal the reference names. A name that is not an
/// artifact filename, or resolves to nothing, is refused.
pub fn artifact_digest(ctx: &Ctx, reference: &str) -> Result<String> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    if parse_artifact_name(filename).is_none() {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    }
    let body = read_located_body(&location)?;
    Ok(format!(
        "sha256:{}",
        hex::encode(Sha256::digest(body.as_bytes()))
    ))
}

/// An artifact's names across its kind transitions, oldest first: each
/// artifact it supersedes, itself, and each successor a published transition
/// gave it. A reference in another project's journal yields references in the
/// same `<journal-dir>::<file>` form, so each entry resolves as given.
pub(crate) fn transition_lineage(ctx: &Ctx, reference: &str) -> Result<Vec<String>> {
    let location = locate_artifact(ctx, reference)?;
    let events = read_events(&location.hot)?;
    Ok(transition_lineage_in(&location.hot, &events, reference))
}

// Publication tests may read both the successor and its prepared body.
// A redirected path or special file cannot establish local publication.
pub(super) fn transition_paths_local(dir: &Path, file: &str) -> bool {
    let local = |path: &Path, directory: bool| match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            }
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    local(&archive_dir(dir), true)
        && local(&dir.join(".transitions"), true)
        && local(&transition_body_path(dir, file), false)
}

/// Only edges incident on this file require checking publication. An
/// incomplete edge is evidence of a transition, never a link to follow.
pub(crate) fn transition_neighbors<'a>(
    dir: &'a Path,
    events: &'a [JournalEvent],
    file: &'a str,
) -> impl Iterator<Item = (&'a str, &'a str, bool)> + 'a {
    events.iter().filter_map(move |event| {
        if event.event != "transition" {
            return None;
        }
        let (from, to) = (event.supersedes.as_deref()?, event.file.as_deref()?);
        if from != file && to != file {
            return None;
        }
        let published = series::bare_artifact_kind(from).is_some()
            && series::bare_artifact_kind(to).is_some()
            && ensure_storage_settled(dir, events, to).is_ok()
            && transition_paths_local(dir, to)
            && event.creates_artifact(dir, events);
        Some((from, to, published))
    })
}

/// Follow published transitions in an already selected journal observation.
pub(crate) fn transition_lineage_in(
    dir: &Path,
    events: &[JournalEvent],
    reference: &str,
) -> Vec<String> {
    let file = split_qualified(reference).map_or(reference, |(_, file)| file);
    let edges: Vec<(&str, &str)> = events
        .iter()
        .filter(|event| {
            event.known() && event.event == "transition" && event.creates_artifact(dir, events)
        })
        .filter_map(|event| Some((event.supersedes.as_deref()?, event.file.as_deref()?)))
        .collect();
    let mut chain = std::collections::VecDeque::from([file]);
    while let Some(&(source, _)) = edges
        .iter()
        .find(|(_, successor)| Some(successor) == chain.front())
    {
        if chain.contains(&source) {
            break;
        }
        chain.push_front(source);
    }
    while let Some(&(_, successor)) = edges
        .iter()
        .find(|(source, _)| Some(source) == chain.back())
    {
        if chain.contains(&successor) {
            break;
        }
        chain.push_back(successor);
    }
    let prefix = split_qualified(reference)
        .map(|(dir, _)| format!("{dir}{REFERENCE_SEPARATOR}"))
        .unwrap_or_default();
    chain
        .into_iter()
        .map(|file| format!("{prefix}{file}"))
        .collect()
}

/// Validate that a reference identifies an existing plan in the hot journal
/// or its cold archive.
#[allow(dead_code)]
pub fn validate_plan_artifact(ctx: &Ctx, reference: &str) -> Result<()> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if kind != "plan" {
        bail!("{filename:?} is a {kind} artifact, not a plan");
    }
    read_located_body(&location)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct PlanReviewPolicy {
    rounds: Option<std::num::NonZeroU32>,
    final_round_max_lines: Option<std::num::NonZeroU64>,
}

/// Read the optional policy block at the top of a plan, following its title.
pub(super) fn plan_review_policy(body: &str) -> Result<PlanReviewPolicy> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PlanPolicy {
        review: PlanReview,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PlanReview {
        rounds: Option<std::num::NonZeroU32>,
        final_round_max_lines: Option<std::num::NonZeroU64>,
    }

    let mut lines = body
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty())
        .peekable();
    lines.next_if(|line| line.starts_with("# "));
    let mut lines = lines.skip_while(|line| line.is_empty() || line.starts_with("planned-by:"));
    if lines.next() != Some("```arc-policy") {
        return Ok(PlanReviewPolicy::default());
    }
    let mut block = String::new();
    for line in lines {
        if line == "```" {
            let policy: PlanPolicy =
                toml::from_str(&block).context("invalid plan review policy")?;
            if policy.review.rounds.is_none() && policy.review.final_round_max_lines.is_none() {
                bail!(
                    "invalid plan review policy: [review] must declare `rounds` or `final_round_max_lines`"
                );
            }
            return Ok(PlanReviewPolicy {
                rounds: policy.review.rounds,
                final_round_max_lines: policy.review.final_round_max_lines,
            });
        }
        block.push_str(line);
        block.push('\n');
    }
    bail!("plan arc-policy block is not closed");
}

/// Read a plan once and capture the exact bytes and planner coordinates used
/// by a brief. The snapshot is immutable state on the brief event, so later
/// edits or corrections to the plan do not rewrite an existing brief. A plan
/// in another project's journal records that journal and the anchor it is
/// bound to.
pub fn plan_source(ctx: &Ctx, reference: &str, slice: &str) -> Result<PlanSource> {
    let location = locate_artifact(ctx, reference)?;
    let filename = location.file.as_str();
    crate::ids::validate_slug(slice)?;
    let Some((_, _, kind)) = parse_artifact_name(filename) else {
        bail!("{filename:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if kind != "plan" {
        bail!("{filename:?} is a {kind} artifact, not a plan");
    }
    let (hot, anchor) = if location.foreign {
        let anchor = recorded_anchor(&location.hot)?;
        (location.hot.clone(), anchor)
    } else {
        let resolution = resolve(&ctx.cwd)?;
        let anchor = resolution.anchor.map(|path| path.display().to_string());
        (resolution.directory, anchor)
    };
    let (path, storage) = if hot.join(filename).is_file() {
        (hot.join(filename), "hot")
    } else if archive_dir(&hot).join(filename).is_file() {
        (archive_dir(&hot).join(filename), "archived")
    } else {
        return Err(missing_artifact(
            &location,
            &format!("{} or its cold archive", hot.display()),
        ));
    };
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let body = String::from_utf8(bytes.clone()).context("plan body is not valid UTF-8")?;
    let events = read_events(&hot)?;
    ensure_storage_settled(&hot, &events, filename)?;
    let metadata = planner_metadata(&body, &events, filename);
    if matches!(metadata.status, "malformed" | "conflict") {
        let refused = metadata
            .refused_correction()
            .map(|id| format!(" (correction {id})"))
            .unwrap_or_default();
        eprintln!(
            "warning: {} planner metadata in {filename}{refused}; no planner credit",
            metadata.status
        );
    }
    let review_policy = plan_review_policy(&body)?;
    Ok(PlanSource {
        review_rounds: review_policy.rounds,
        final_round_max_lines: review_policy.final_round_max_lines,
        anchor,
        journal_dir: hot.display().to_string(),
        filename: filename.to_string(),
        slice: slice.to_string(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        planners: metadata.planners,
        planner_status: metadata.status.to_string(),
        provenance_basis: format!("{}:{storage}", metadata.basis),
    })
}
