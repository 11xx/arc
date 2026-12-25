use super::*;

/// Write a commit holding `tree` under the given parents, touching no ref.
///
/// It exists so a tree belonging to no branch can be checked out, named by
/// evidence, and pinned. The parents record which two sides produced it, so a
/// reader can see what it is a merge of.
pub fn commit_tree_with_parents(
    cwd: &Path,
    tree: &str,
    parents: &[&str],
    message: &str,
) -> Result<String> {
    let mut args = vec!["commit-tree", tree];
    for parent in parents {
        args.push("-p");
        args.push(parent);
    }
    args.push("-m");
    args.push(message);
    git(cwd, &args)
}

/// Write a commit holding `tree` onto `parent`, naming `committer` as its
/// committer, touching no ref. The committer's email, and the author, are
/// Git's configured identity.
pub fn commit_tree_committed_by(
    cwd: &Path,
    tree: &str,
    parent: &str,
    message: &str,
    committer: &str,
) -> Result<String> {
    let mut command = git_command_for(cwd);
    command
        .args(["commit-tree", tree, "-p", parent, "-m", message])
        .current_dir(cwd)
        .env("GIT_COMMITTER_NAME", committer);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if !out.status.success() {
        bail!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Who did something to a commit, and when, exactly as the commit object
/// spells it.
///
/// The date keeps Git's own `<seconds> <±hhmm>` spelling rather than a parsed
/// timestamp. A rewrite that reformatted it would move the commit's offset to
/// whatever the rewriting machine happened to be set to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStamp {
    pub name: String,
    pub email: String,
    pub date: String,
}

impl CommitStamp {
    /// The date in the form `git commit-tree` reads from the environment.
    fn git_date(&self) -> String {
        format!("@{}", self.date)
    }

    /// The identity as a commit or tag object header value spells it.
    fn git_line(&self) -> String {
        format!("{} <{}> {}", self.name, self.email, self.date)
    }

    fn parse(line: &str, what: &str) -> Result<Self> {
        let open = line
            .find('<')
            .with_context(|| format!("commit {what} {line:?} names no email"))?;
        let close = line[open..]
            .find('>')
            .map(|offset| open + offset)
            .with_context(|| format!("commit {what} {line:?} names no email"))?;
        Ok(Self {
            name: line[..open].trim_end().to_string(),
            email: line[open + 1..close].to_string(),
            date: line[close + 1..].trim().to_string(),
        })
    }
}

/// One commit header as the object spells it: the field name, and the whole
/// block it occupies — its `field value` line plus each continuation line
/// indented by one space, newline-separated and without a trailing newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHeader {
    pub field: String,
    pub block: String,
}

/// The header fields this module reads into named parts. Everything else is
/// carried and never inspected.
pub(super) const INTERPRETED_HEADERS: [&str; 5] =
    ["tree", "parent", "author", "committer", "encoding"];

/// A commit object as the database holds it: everything a rewrite has to
/// carry forward unchanged.
///
/// The message is bytes. A commit message is not required to be UTF-8 — that
/// is what the `encoding` header is for — and a rewrite that decoded and
/// re-encoded one would change the object it claims to have only re-signed.
///
/// The headers are the object's own lines, in the object's own order, and they
/// are what a recreation writes back. The named fields beside them are the
/// same information parsed, because `commit-tree` takes the tree, the parents
/// and the identity stamps as arguments and environment rather than as text.
/// Two representations of one thing is the price of not being the only writer;
/// the verbatim one is authoritative, and a commit whose parsed form does not
/// spell its headers back exactly is recreated from the headers.
#[derive(Debug, Clone)]
pub struct RawCommit {
    pub tree: String,
    pub parents: Vec<String>,
    pub author: CommitStamp,
    pub committer: CommitStamp,
    pub encoding: Option<String>,
    /// Every header the object carries, in order. The signature headers are
    /// absent by construction: a recreated commit is signed afresh or not at
    /// all, so carrying the old `gpgsig` forward would attest to an object
    /// that no longer exists.
    pub headers: Vec<RawHeader>,
    pub message: Vec<u8>,
}

impl RawCommit {
    /// The field name of each header this module does not interpret, for a
    /// caller that has to say which headers a commit carries. `mergetag`,
    /// which a merge of a signed tag carries, is the common one.
    pub fn extra_header_fields(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter(|header| !INTERPRETED_HEADERS.contains(&header.field.as_str()))
            .map(|header| header.field.clone())
            .collect()
    }

    /// Whether `git commit-tree` writes this object's non-parent bytes back
    /// exactly.
    ///
    /// `commit-tree` emits the headers it has flags for, in its own order,
    /// with the identity lines rebuilt from the parts it was given. That
    /// reproduces most commits and not all of them: a carried header, a
    /// header before `encoding`, or an identity line spelled with unusual
    /// whitespace all come back as different bytes — a different object,
    /// presented as the same commit with a new signature. Parent values are
    /// exempt because replacing them is what a rewrite does; their position
    /// is not.
    pub fn commit_tree_writes_it_back(&self) -> bool {
        let mut wanted: Vec<(&str, String)> = vec![("tree", format!("tree {}", self.tree))];
        wanted.extend(self.parents.iter().map(|_| ("parent", String::new())));
        wanted.push(("author", format!("author {}", self.author.git_line())));
        wanted.push((
            "committer",
            format!("committer {}", self.committer.git_line()),
        ));
        if let Some(encoding) = &self.encoding {
            wanted.push(("encoding", format!("encoding {encoding}")));
        }
        self.headers.len() == wanted.len()
            && self
                .headers
                .iter()
                .zip(&wanted)
                .all(|(have, (field, block))| {
                    have.field == *field && (*field == "parent" || &have.block == block)
                })
    }
}

/// Every commit in `base..head`, oldest first, with its message.
pub fn range_messages(cwd: &Path, base: &str, head: &str) -> Result<Vec<(String, Vec<u8>)>> {
    if let Some(messages) = listing::range_messages(cwd, base, head) {
        return Ok(messages);
    }
    // Even a concrete range can change with shallow boundaries or replacement
    // refs. Its ordered walk belongs to this mutable observation only.
    let walk = || git(cwd, &["rev-list", "--reverse", &format!("{base}..{head}")]);
    let commits = if concrete_pair(base, head) {
        answers::maybe_cached_text(cwd, &["message_walk", base, head], false, || {
            let commits = walk()?;
            if !commits.lines().all(is_full_object_id) {
                bail!("invalid git rev-list response");
            }
            let concrete = commits
                .lines()
                .next()
                .is_some_and(|id| id.len() == base.len());
            Ok((Some(commits), concrete))
        })?
        .context("git omitted commit walk")?
    } else {
        walk()?
    };
    let revisions: Vec<_> = commits.lines().collect();
    let read = read_listed_commits(cwd, &revisions)?;
    Ok(revisions
        .into_iter()
        .zip(read)
        .map(|(revision, commit)| (revision.to_string(), commit.message))
        .collect())
}

/// Listing and trailer walks supply concrete commit IDs. Share their ordinary
/// object stream, keeping raw identity reads and bounded commands separate.
pub(super) fn read_listed_commits(cwd: &Path, revisions: &[&str]) -> Result<Vec<RawCommit>> {
    if !revisions.is_empty() && revisions.iter().all(|rev| is_full_object_id(rev)) {
        if let Some(commits) = with_object_reader(cwd, |reader| {
            revisions
                .iter()
                .map(|rev| match reader.contents(rev.as_bytes())? {
                    Object::Found { kind, bytes } if kind == "commit" => {
                        parse_commit_object(&bytes).ok()
                    }
                    _ => None,
                })
                .collect()
        }) {
            return Ok(commits);
        }
    }
    read_commits(cwd, revisions)
}

/// Read one commit object whole.
pub fn read_commit(cwd: &Path, rev: &str) -> Result<RawCommit> {
    let spec = format!("{rev}^{{commit}}");
    let raw = match batch_contents(cwd, spec.as_bytes()) {
        Some(Object::Found { kind, bytes, .. }) if kind == "commit" => bytes,
        _ => git_bytes(cwd, &["cat-file", "commit", rev])?,
    };
    parse_commit_object(&raw)
        .with_context(|| format!("cannot read commit {rev} in {}", cwd.display()))
}

/// Read commit objects in query order through one `cat-file --batch` process.
/// Annotated tags are peeled to commits, as with `read_commit`.
pub fn read_commits(cwd: &Path, revisions: &[&str]) -> Result<Vec<RawCommit>> {
    read_commits_with(cwd, revisions, false)
}

/// Read raw commit objects without following Git replacement refs.
pub(crate) fn read_commits_raw(cwd: &Path, revisions: &[&str]) -> Result<Vec<RawCommit>> {
    read_commits_with(cwd, revisions, true)
}

pub(super) fn read_commits_with(
    cwd: &Path,
    revisions: &[&str],
    no_replace_objects: bool,
) -> Result<Vec<RawCommit>> {
    if revisions.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = String::new();
    for revision in revisions {
        if revision.is_empty() || revision.contains(['\n', '\r', '\0']) {
            bail!("invalid commit revision {revision:?}");
        }
        query.push_str(revision);
        query.push_str("^{commit}\n");
    }
    let args: &[&str] = if no_replace_objects {
        &["--no-replace-objects", "cat-file", "--batch"]
    } else {
        &["cat-file", "--batch"]
    };
    let output = git_piped(cwd, args, query.as_bytes())?;
    let mut remaining = output.as_slice();
    let mut commits = Vec::with_capacity(revisions.len());
    for revision in revisions {
        let commit = (|| -> Result<RawCommit> {
            let newline = remaining
                .iter()
                .position(|byte| *byte == b'\n')
                .context("batch response has no header")?;
            let header = std::str::from_utf8(&remaining[..newline])?;
            let fields: Vec<_> = header.split_whitespace().collect();
            if fields.len() != 3 || fields[1] != "commit" {
                bail!("unexpected batch response: {header}");
            }
            let size: usize = fields[2].parse().context("invalid batch object size")?;
            remaining = &remaining[newline + 1..];
            if remaining.get(size) != Some(&b'\n') {
                bail!("batch response has a truncated object or missing terminator");
            }
            let raw = &remaining[..size];
            remaining = &remaining[size + 1..];
            parse_commit_object(raw)
        })()
        .with_context(|| format!("cannot read commit {revision} in {}", cwd.display()))?;
        commits.push(commit);
    }
    if !remaining.is_empty() {
        bail!("batch response contains extra objects");
    }
    Ok(commits)
}

/// Split a commit object into its headers and its message.
///
/// A header value may continue onto following lines, each indented by one
/// space; that is how a signature and a `mergetag` are stored. The message
/// begins after the first empty line and is taken verbatim to the end of the
/// object.
///
/// Every header is kept verbatim, in the order the object holds them, so a
/// commit is recreated with the headers it had rather than with the ones arc
/// knows about. The exceptions are the signature headers, which describe an
/// object that a recreation replaces. A header line ends at a line feed
/// alone, as Git reads it, so a carriage return before one is part of the
/// header's bytes.
pub(super) fn parse_commit_object(raw: &[u8]) -> Result<RawCommit> {
    let split = raw
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .context("commit object has no message")?;
    let (headers, message) = (&raw[..split], &raw[split + 2..]);
    let headers = std::str::from_utf8(headers).context("commit headers are not UTF-8")?;
    let mut tree = None;
    let mut parents = Vec::new();
    let mut author = None;
    let mut committer = None;
    let mut encoding = None;
    let mut kept: Vec<RawHeader> = Vec::new();
    // Whether the header being read is one to keep, so its continuation lines
    // travel with it. Only a signature is dropped, and its continuation lines
    // go with it.
    let mut keeping = false;
    for line in headers.split('\n') {
        if line.starts_with(' ') {
            if keeping {
                let header = kept.last_mut().expect("a kept header to extend");
                header.block.push('\n');
                header.block.push_str(line);
            }
            continue;
        }
        let (field, value) = line.split_once(' ').unwrap_or((line, ""));
        keeping = !matches!(field, "gpgsig" | "gpgsig-sha256");
        match field {
            "tree" => tree = Some(value.to_string()),
            "parent" => parents.push(value.to_string()),
            "author" => author = Some(CommitStamp::parse(value, "author")?),
            "committer" => committer = Some(CommitStamp::parse(value, "committer")?),
            "encoding" => encoding = Some(value.to_string()),
            _ => {}
        }
        if keeping {
            kept.push(RawHeader {
                field: field.to_string(),
                block: line.to_string(),
            });
        }
    }
    Ok(RawCommit {
        tree: tree.context("commit object names no tree")?,
        parents,
        author: author.context("commit object names no author")?,
        committer: committer.context("commit object names no committer")?,
        encoding,
        headers: kept,
        message: message.to_vec(),
    })
}

/// Write a commit holding `tree` under the given parents, carrying the given
/// author, committer, dates, encoding and message bytes, and signed when a
/// key is asked for. Touches no ref.
///
/// Recreating a commit this way changes its signature and its parents and
/// nothing else, so a commit rebuilt with the same inputs and no signature
/// has the same object id it started with.
///
/// `commit-tree` writes the headers it has flags for, in its own order, from
/// the parts it is given, so a commit whose header text it cannot spell back
/// is refused here and belongs to [`write_commit_object`], which assembles the
/// object itself. Refusing keeps the guarantee above true: a path that
/// silently reordered a header or reformatted an identity line would produce a
/// commit that is not the one it claims to have only re-signed.
/// Whether Git's effective `commit.gpgsign` setting is enabled in `cwd`.
///
/// Git accepts multiple boolean spellings (`true`, `yes`, `on`, `1`, etc.),
/// so Git itself resolves the value. Unset resolves to `false`.
pub fn commit_gpgsign(cwd: &Path) -> Result<bool> {
    let mut command = git_command_for(cwd);
    command
        .args(["config", "--get", "--type=bool", "commit.gpgsign"])
        .current_dir(cwd);
    let out = command_output(&mut command).context("cannot read git config commit.gpgsign")?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim() == "true")
    } else if out.status.code() == Some(1) {
        Ok(false)
    } else {
        bail!(
            "cannot read git config commit.gpgsign: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
}

pub fn commit_tree_as(
    cwd: &Path,
    commit: &RawCommit,
    sign: Option<Option<&str>>,
) -> Result<String> {
    let RawCommit {
        tree,
        parents,
        author,
        committer,
        encoding,
        headers: _,
        message,
    } = commit;
    if !commit.commit_tree_writes_it_back() {
        bail!(
            "git commit-tree cannot write back the headers of the commit holding tree {tree}: {}",
            commit
                .headers
                .iter()
                .map(|header| header.field.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let mut args: Vec<String> = Vec::new();
    // The encoding header is written from configuration, so it travels as
    // configuration rather than as a flag `commit-tree` does not have.
    if let Some(encoding) = encoding {
        args.push("-c".into());
        args.push(format!("i18n.commitEncoding={encoding}"));
    }
    args.push("commit-tree".into());
    args.push(tree.clone());
    for parent in parents {
        args.push("-p".into());
        args.push(parent.clone());
    }
    if let Some(key) = sign {
        args.push(match key {
            Some(key) => format!("-S{key}"),
            None => "-S".into(),
        });
    }
    let mut command = git_command_for(cwd);
    command
        .args(&args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", &author.name)
        .env("GIT_AUTHOR_EMAIL", &author.email)
        .env("GIT_AUTHOR_DATE", author.git_date())
        .env("GIT_COMMITTER_NAME", &committer.name)
        .env("GIT_COMMITTER_EMAIL", &committer.email)
        .env("GIT_COMMITTER_DATE", committer.git_date())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _answers = answers::command_scope(&command);
    let mut child = command
        .counted_spawn()
        .context("cannot run git commit-tree")?;
    let mut stdin = child.stdin.take().context("git commit-tree has no stdin")?;
    let message = message.to_vec();
    // The message goes out on its own thread for the same reason every other
    // piped Git call here does: a message larger than the pipe buffer
    // deadlocks a writer that is not being read from.
    let writer = thread::spawn(move || crate::process_group::write_input(&mut stdin, &message));
    let out = child.wait_with_output().context("git commit-tree failed")?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("the commit-tree writer thread panicked"))??;
    if !out.status.success() {
        bail!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Write the same commit [`commit_tree_as`] would, by assembling the object
/// text and hashing it, so every header the commit carries survives.
///
/// The header order is the object's own, with the signature last, which is
/// why a commit whose headers `commit-tree` would have written in that same
/// order comes out with the object id `commit-tree` would have given it.
pub fn write_commit_object(
    cwd: &Path,
    commit: &RawCommit,
    sign: Option<Option<&str>>,
) -> Result<String> {
    let unsigned = commit_object_text(commit, None);
    let object = match sign {
        Some(key) => {
            let signature = openpgp_sign(cwd, &unsigned, key)?;
            commit_object_text(commit, Some(&signature))
        }
        None => unsigned,
    };
    hash_object(cwd, "commit", &object)
}

/// One commit object, exactly as the database holds it: every header line the
/// commit carried, in the order it carried them, with the `parent` lines
/// replaced by the parents the commit now has and the signature written last.
///
/// Only two things about the header text are ever arc's own. Parents are, and
/// they go where the object had them — after `tree` for a commit that had
/// none, since that is where Git puts the first one. The signature is, and it
/// goes last, since that is where Git puts it and it covers everything above.
pub(super) fn commit_object_text(commit: &RawCommit, signature: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    let parents = |out: &mut Vec<u8>| {
        for parent in &commit.parents {
            out.extend_from_slice(b"parent ");
            out.extend_from_slice(parent.as_bytes());
            out.push(b'\n');
        }
    };
    let had_parents = commit.headers.iter().any(|header| header.field == "parent");
    let mut written = commit.parents.is_empty();
    for header in &commit.headers {
        if header.field == "parent" {
            if !written {
                parents(&mut out);
                written = true;
            }
            continue;
        }
        out.extend_from_slice(header.block.as_bytes());
        out.push(b'\n');
        if !written && !had_parents && header.field == "tree" {
            parents(&mut out);
            written = true;
        }
    }
    if let Some(signature) = signature {
        out.extend_from_slice(&folded_header("gpgsig", signature));
    }
    out.push(b'\n');
    out.extend_from_slice(&commit.message);
    out
}

/// A header whose value spans lines, written the way Git stores one: the
/// first line after the field name, every later line indented by one space.
pub(super) fn folded_header(field: &str, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, line) in value
        .strip_suffix(b"\n")
        .unwrap_or(value)
        .split(|byte| *byte == b'\n')
        .enumerate()
    {
        if index == 0 {
            out.extend_from_slice(field.as_bytes());
        }
        out.push(b' ');
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out
}

/// An annotated tag object as the database holds it.
///
/// The message is bytes for the same reason a commit's is, and the headers
/// under the tag name — the tagger line, and an `encoding` where there is one
/// — travel verbatim, so re-pointing a tag carries its authorship and date
/// rather than restating them.
#[derive(Debug, Clone)]
pub struct RawTag {
    pub object: String,
    pub kind: String,
    pub name: String,
    pub headers: Vec<String>,
    pub message: Vec<u8>,
    /// Whether the original carried a signature over its own text.
    pub signed: bool,
}

/// Read one annotated tag object whole.
pub fn read_tag(cwd: &Path, rev: &str) -> Result<RawTag> {
    let spec = format!("{rev}^{{tag}}");
    let raw = match batch_contents(cwd, spec.as_bytes()) {
        Some(Object::Found { kind, bytes, .. }) if kind == "tag" => bytes,
        _ => git_bytes(cwd, &["cat-file", "tag", rev])?,
    };
    parse_tag_object(&raw).with_context(|| format!("cannot read tag {rev} in {}", cwd.display()))
}

pub(super) const PGP_SIGNATURE: &[u8] = b"-----BEGIN PGP SIGNATURE-----";

pub(super) fn parse_tag_object(raw: &[u8]) -> Result<RawTag> {
    let split = raw
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .context("tag object has no message")?;
    let (headers, body) = (&raw[..split], &raw[split + 2..]);
    let headers = std::str::from_utf8(headers).context("tag headers are not UTF-8")?;
    let mut object = None;
    let mut kind = None;
    let mut name = None;
    let mut carried: Vec<String> = Vec::new();
    for line in headers.split('\n') {
        if line.starts_with(' ') {
            if let Some(block) = carried.last_mut() {
                block.push('\n');
                block.push_str(line);
            }
            continue;
        }
        let (field, value) = line.split_once(' ').unwrap_or((line, ""));
        match field {
            "object" => object = Some(value.to_string()),
            "type" => kind = Some(value.to_string()),
            "tag" => name = Some(value.to_string()),
            _ => carried.push(line.to_string()),
        }
    }
    // A tag's signature is appended to its message rather than held in a
    // header, so the message is everything up to where the signature starts.
    let signature = body
        .windows(PGP_SIGNATURE.len())
        .position(|window| window == PGP_SIGNATURE);
    Ok(RawTag {
        object: object.context("tag object names no object")?,
        kind: kind.context("tag object names no type")?,
        name: name.context("tag object names no tag")?,
        headers: carried,
        message: body[..signature.unwrap_or(body.len())].to_vec(),
        signed: signature.is_some(),
    })
}

/// Write an annotated tag object, signed when a key is asked for. Touches no
/// ref.
pub fn write_tag_object(cwd: &Path, tag: &RawTag, sign: Option<Option<&str>>) -> Result<String> {
    let mut object = tag_object_text(tag);
    if let Some(key) = sign {
        let signature = openpgp_sign(cwd, &object, key)?;
        object.extend_from_slice(&signature);
    }
    hash_object(cwd, "tag", &object)
}

/// One tag object up to its signature, which is what a tag signature covers.
pub(super) fn tag_object_text(tag: &RawTag) -> Vec<u8> {
    let mut out = Vec::new();
    for (field, value) in [
        ("object", &tag.object),
        ("type", &tag.kind),
        ("tag", &tag.name),
    ] {
        out.extend_from_slice(format!("{field} {value}\n").as_bytes());
    }
    for block in &tag.headers {
        out.extend_from_slice(block.as_bytes());
        out.push(b'\n');
    }
    out.push(b'\n');
    out.extend_from_slice(&tag.message);
    out
}

/// Store an object of the given type and answer with its name.
pub(super) fn hash_object(cwd: &Path, kind: &str, object: &[u8]) -> Result<String> {
    let out = git_piped(cwd, &["hash-object", "-t", kind, "-w", "--stdin"], object)?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// Git with `input` on its standard input, answering with its standard
/// output. The editor pins every other Git call here gets apply to these too.
#[track_caller]
pub(crate) fn git_piped(cwd: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let mut command = git_command_for(cwd);
    command.current_dir(cwd);
    piped_output_with(command, "git", &owned, input)
}

/// Replace the note `commit` holds under `refs/notes/<name>` with `text`.
pub fn set_note(cwd: &Path, name: &str, commit: &str, text: &str) -> Result<()> {
    let notes = format!("--ref={name}");
    git_piped(
        cwd,
        &["notes", &notes, "add", "-f", "-F", "-", commit],
        text.as_bytes(),
    )?;
    Ok(())
}

/// The note `commit` holds under `refs/notes/<name>`, if any.
pub fn read_note(cwd: &Path, name: &str, commit: &str) -> Result<Option<String>> {
    let notes = format!("--ref={name}");
    let output = git_command_for(cwd)
        .args(["notes", &notes, "show", commit])
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// Every commit that holds a note under `refs/notes/<name>`.
pub fn noted_commits(cwd: &Path, name: &str) -> Result<Vec<String>> {
    let notes = format!("--ref={name}");
    Ok(git(cwd, &["notes", &notes, "list"])?
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, commit)| commit.to_string()))
        .collect())
}

/// An armored detached signature over `payload`, made by the OpenPGP program
/// and key Git itself would use.
///
/// `--key` names the key when the caller has one; otherwise it is
/// `user.signingkey`, and where that is unset the signing program's own
/// default key. A repository configured for a signature format this cannot
/// produce is refused rather than signed with the wrong one.
pub(super) fn openpgp_sign(cwd: &Path, payload: &[u8], key: Option<&str>) -> Result<Vec<u8>> {
    let format = config_value(cwd, "gpg.format")?.unwrap_or_else(|| "openpgp".to_string());
    if format != "openpgp" {
        bail!(
            "gpg.format is {format}; carrying a commit's other headers through a rewrite \
             assembles the object here, and only an openpgp signature can be made over it"
        );
    }
    let program = config_value(cwd, "gpg.program")?.unwrap_or_else(|| "gpg".to_string());
    let key = match key {
        Some(key) => Some(key.to_string()),
        None => config_value(cwd, "user.signingkey")?,
    };
    let mut args: Vec<String> = vec![
        "--status-fd=2".into(),
        "--detach-sign".into(),
        "--armor".into(),
    ];
    if let Some(key) = &key {
        args.push("--local-user".into());
        args.push(key.clone());
    }
    let signature = piped_output(&program, &args, payload, |command| {
        command.current_dir(cwd);
    })
    .with_context(|| format!("cannot sign with {program}"))?;
    if !signature.starts_with(PGP_SIGNATURE) {
        bail!("{program} produced no armored signature");
    }
    Ok(signature)
}

/// One Git configuration value, or nothing where it is unset.
pub(super) fn config_value(cwd: &Path, key: &str) -> Result<Option<String>> {
    let mut command = git_command_for(cwd);
    command.args(["config", "--get", key]).current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to read git config in {}", cwd.display()))?;
    if !out.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}

/// Every Git configuration entry whose key matches `key_pattern`, as
/// `(key, value)`. Nothing matching, or a configuration Git cannot read, is
/// no entries.
pub(super) fn config_entries(cwd: &Path, key_pattern: &str) -> Result<Vec<(String, String)>> {
    let mut command = git_command_for(cwd);
    command
        .args(["config", "-z", "--get-regexp", key_pattern])
        .current_dir(cwd);
    let out = command_output(&mut command)
        .with_context(|| format!("failed to read git config in {}", cwd.display()))?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect())
}
