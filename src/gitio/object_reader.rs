use super::*;

/// Metadata returned by `cat-file --batch-command -Z` for `info <name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ObjectInfo {
    Found { id: String, kind: String },
    Missing,
    Ambiguous,
}

/// An object returned by `cat-file --batch-command -Z` for `contents <name>`.
#[derive(Clone)]
pub(super) enum Object {
    Found { kind: String, bytes: Vec<u8> },
    Submodule,
    Missing,
}

/// One `cat-file --batch-command -Z` kept open per resolved administrative Git
/// directory, serving metadata (`info`) and content (`contents`) queries over
/// NUL-delimited framing so paths with whitespace, newlines, or non-UTF-8 bytes
/// stay unambiguous. Dropping the reader always closes its pipes and reaps the
/// child process.
pub(super) struct ObjectReader {
    pub(super) child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
}

impl Drop for ObjectReader {
    fn drop(&mut self) {
        self.stdin.take();
        self.stdout.take();
        let _ = self.child.wait();
    }
}

impl ObjectReader {
    pub(super) fn spawn(cwd: &Path) -> Option<Self> {
        let mut child = git_command_for(cwd)
            .args(["cat-file", "--batch-command", "-Z"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .counted_spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = std::io::BufReader::new(child.stdout.take()?);
        Some(Self {
            child,
            stdin: Some(stdin),
            stdout: Some(stdout),
        })
    }

    fn write_command(&mut self, verb: &[u8], name: &[u8]) -> Option<()> {
        if name.is_empty() || name.contains(&b'\0') {
            return None;
        }
        let mut command = Vec::with_capacity(verb.len() + 1 + name.len() + 1);
        command.extend_from_slice(verb);
        command.push(b' ');
        command.extend_from_slice(name);
        command.push(b'\0');
        crate::process_group::write_input(self.stdin.as_mut()?, &command).ok()
    }

    fn read_header(&mut self) -> Option<Vec<u8>> {
        use std::io::BufRead;
        let mut header = Vec::new();
        let read = self.stdout.as_mut()?.read_until(b'\0', &mut header).ok()?;
        if read == 0 || header.pop() != Some(b'\0') {
            return None;
        }
        Some(header)
    }

    /// Resolve object metadata without transferring body bytes.
    pub(super) fn info(&mut self, name: &[u8]) -> Option<ObjectInfo> {
        self.write_command(b"info", name)?;
        let header = self.read_header()?;
        if header.strip_suffix(b" missing") == Some(name) {
            return Some(ObjectInfo::Missing);
        }
        if header.strip_suffix(b" ambiguous") == Some(name) {
            return Some(ObjectInfo::Ambiguous);
        }
        let header = std::str::from_utf8(&header).ok()?;
        let mut fields = header.split(' ');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(id), Some("submodule"), None, None) => Some(ObjectInfo::Found {
                id: id.to_string(),
                kind: "submodule".to_string(),
            }),
            (Some(id), Some(kind), Some(size), None) if size.parse::<usize>().is_ok() => {
                Some(ObjectInfo::Found {
                    id: id.to_string(),
                    kind: kind.to_string(),
                })
            }
            _ => None,
        }
    }

    /// Read object metadata and raw bytes, or `Missing`, or `None` on any
    /// answer the caller should ask Git directly to diagnose (such as an
    /// ambiguous abbreviation).
    pub(super) fn contents(&mut self, name: &[u8]) -> Option<Object> {
        self.write_command(b"contents", name)?;
        let header = self.read_header()?;
        if header.strip_suffix(b" missing") == Some(name) {
            return Some(Object::Missing);
        }
        let header = std::str::from_utf8(&header).ok()?;
        let mut fields = header.split(' ');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(_id), Some("submodule"), None, None) => Some(Object::Submodule),
            (Some(_id), Some(kind), Some(size), None) => {
                let size: usize = size.parse().ok()?;
                let mut bytes = vec![0; size + 1];
                self.stdout.as_mut()?.read_exact(&mut bytes).ok()?;
                bytes.pop().filter(|end| *end == b'\0')?;
                Some(Object::Found {
                    kind: kind.to_string(),
                    bytes,
                })
            }
            _ => None,
        }
    }
}

/// One object stream for a bounded tree comparison.
pub(crate) struct BlobReader(ObjectReader);

impl BlobReader {
    pub fn new(cwd: &Path) -> Result<Self> {
        Ok(Self(
            ObjectReader::spawn(cwd).context("cannot start budget blob reader")?,
        ))
    }

    pub fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        match self.0.contents(oid.as_bytes()) {
            Some(Object::Found { kind, bytes }) if kind == "blob" => Ok(bytes),
            _ => bail!("budget blob unavailable: {oid}"),
        }
    }
}

/// Whether a Git revision/path specification depends on the caller's working
/// subdirectory (`<rev>:./...`, `<rev>:../...`, `:./...`, `:../...`, `<rev>:.`,
/// `<rev>:..`). Such specs cannot share a repository-wide cache or an
/// admin-keyed batch reader started in another directory.
pub(super) fn is_cwd_sensitive_spec(spec: &[u8]) -> bool {
    spec.iter()
        .enumerate()
        .any(|(index, byte)| *byte == b':' && is_cwd_sensitive_path_bytes(&spec[index + 1..]))
}

/// Per-admin reader slot state. Marking a slot `retired` under its lock when
/// `close_object_readers` drains the map prevents a concurrent caller that
/// cloned the slot earlier from spawning a detached reader after invalidation.
#[derive(Default)]
pub(super) struct ReaderSlotState {
    pub(super) reader: Option<ObjectReader>,
    pub(super) retired: bool,
}

/// Each administrative Git directory's reader behind its own lock: primary
/// checkouts and their `.git` directory share one reader while linked worktrees
/// and nested repositories stay isolated.
pub(super) type ObjectReaderSlot = std::sync::Arc<std::sync::Mutex<ReaderSlotState>>;

pub(super) static OBJECT_READERS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, ObjectReaderSlot>>,
> = std::sync::OnceLock::new();

pub(super) fn with_object_reader<T>(
    cwd: &Path,
    query: impl FnOnce(&mut ObjectReader) -> Option<T>,
) -> Option<T> {
    query_object_reader(cwd, true, query)
}

/// A speculative question can use an open stream without launching an
/// extra process when its answer would still need an independent Git walk.
pub(super) fn query_object_reader<T>(
    cwd: &Path,
    start: bool,
    query: impl FnOnce(&mut ObjectReader) -> Option<T>,
) -> Option<T> {
    // Bounded reads use the runner that kills and reaps a timed-out process group.
    if COMMAND_DEADLINE.get().is_some() || !answers::reads_are_stable() {
        return None;
    }
    let repository = answers::repository(cwd)?;
    let slot = {
        let mut readers = OBJECT_READERS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match readers.get(&repository.admin) {
            Some(slot) => std::sync::Arc::clone(slot),
            None if !start => return None,
            None => std::sync::Arc::clone(readers.entry(repository.admin).or_default()),
        }
    };
    let mut state = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.retired || !answers::reads_are_stable() {
        return None;
    }
    if start && state.reader.is_none() {
        state.reader = Some(ObjectReader::spawn(cwd)?);
    }
    let answer = query(state.reader.as_mut()?);
    if answer.is_none() {
        state.reader.take();
    }
    answer
}

pub(super) fn batch_info(cwd: &Path, name: &[u8]) -> Option<ObjectInfo> {
    if is_cwd_sensitive_spec(name) {
        return None;
    }
    with_object_reader(cwd, |reader| reader.info(name))
}

pub(super) fn batch_contents(cwd: &Path, name: &[u8]) -> Option<Object> {
    if is_cwd_sensitive_spec(name) {
        return None;
    }
    with_object_reader(cwd, |reader| reader.contents(name))
}
