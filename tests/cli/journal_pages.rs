use super::common::*;

fn note(repo: &Repo, cwd: &Path, topic: &str, body: &str) -> String {
    let out = stdout(
        repo.arc(cwd)
            .args(["journal", "note", topic, "--body-file", "-"])
            .write_stdin(body.to_string()),
    );
    Path::new(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

fn append(repo: &Repo, cwd: &Path, file: &str, title: &str, body: &str) -> String {
    stdout(
        repo.arc(cwd)
            .args([
                "journal",
                "append",
                file,
                "--body-file",
                "-",
                "--title",
                title,
            ])
            .write_stdin(body.to_string()),
    );
    let dir = PathBuf::from(stdout(repo.arc(cwd).args(["journal", "dir"])).trim());
    journal_event_log(&dir)
        .iter()
        .rev()
        .find(|event| event["event"] == "evidence")
        .and_then(|event| event["evidence_id"].as_str())
        .unwrap()
        .to_string()
}

fn render(
    repo: &Repo,
    cwd: &Path,
    address: &str,
    extra: &[&str],
) -> (std::process::Output, PathBuf) {
    let out = repo.home.join("page.html");
    let _ = fs::remove_file(&out);
    let mut cmd = repo.arc(cwd);
    cmd.args(["journal", "render", address, "--out", out.to_str().unwrap()]);
    cmd.args(extra);
    (cmd.output().unwrap(), out)
}

fn sibling_project(repo: &Repo, name: &str) -> PathBuf {
    let root = repo.root.parent().unwrap().join(name);
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "master"]);
    git(&root, &["config", "user.name", "Tester"]);
    git(&root, &["config", "user.email", "tester@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("README.md"), "other\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "init"]);
    fs::canonicalize(root).unwrap()
}

/// Whole-artifact display and rendering require a regular body in hot or cold
/// storage. A second name linked to a note must not become another artifact.
#[test]
fn whole_artifacts_require_regular_bodies_in_both_stores() {
    let repo = Repo::new();
    let file = note(&repo, &repo.root, "original", "# Original\n");
    let hot = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    fs::create_dir_all(&cold).unwrap();
    let alias = file.replace("-original-", "-alias-");
    let mut accepted = Vec::new();
    for dir in [&hot, &cold] {
        let link = dir.join(&alias);
        std::os::unix::fs::symlink(hot.join(&file), &link).unwrap();
        for command in ["show", "render"] {
            let output = repo
                .arc(&repo.root)
                .args(["journal", command, &alias])
                .output()
                .unwrap();
            if output.status.success() || !output.stdout.is_empty() {
                accepted.push((dir.clone(), command));
            }
        }
        fs::remove_file(link).unwrap();
    }
    assert!(
        accepted.is_empty(),
        "accepted linked artifact bodies: {accepted:?}"
    );
}

/// A heading belongs to its author unless this artifact records the
/// amendment. Its heading and text must survive even after an appended block.
#[test]
fn ordinary_amendment_headings_keep_their_text() {
    let repo = Repo::new();
    let file = note(
        &repo,
        &repo.root,
        "draft",
        "# Draft\n\n### Correction notes\n\nFirst paragraph.\n",
    );
    append(
        &repo,
        &repo.root,
        &file,
        "Updates",
        "### Retraction notes\n\nSecond paragraph.\n",
    );
    let (output, page) = render(&repo, &repo.root, &file, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(page).unwrap();
    for text in [
        "Correction notes",
        "First paragraph.",
        "Retraction notes",
        "Second paragraph.",
    ] {
        assert!(html.contains(text), "missing authored text {text:?}");
    }
}

/// Published destinations take the page's privacy mode. Refusal writes
/// nothing, stripping keeps the citation as text, and keeping preserves the link.
#[test]
fn published_links_honor_the_page_privacy_mode() {
    let repo = Repo::new();
    let target = note(&repo, &repo.root, "target", "# Target\n");
    let url = "https://journal.example.lan/copy";
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "published", &target, "--url", url]),
    );
    let file = note(
        &repo,
        &repo.root,
        "citation",
        &format!("# Citation\n\nSee {target} and `{target}`.\n"),
    );
    let (refused, path) = render(&repo, &repo.root, &file, &[]);
    assert!(
        !refused.status.success() && !path.exists(),
        "accepted a private publication link"
    );
    for (flag, keep) in [("--strip-private", false), ("--keep-private", true)] {
        let (output, page) = render(&repo, &repo.root, &file, &[flag]);
        assert!(output.status.success(), "{output:?}");
        let html = fs::read_to_string(page).unwrap();
        assert!(html.contains(&target));
        assert_eq!(html.contains("journal.example.lan"), keep);
    }
}

/// A withdrawal notice uses the same privacy mode as the Markdown below it.
/// Reading its reason back from the event must not restore stripped text.
#[test]
fn stripped_withdrawal_keeps_the_reason_private() {
    let repo = Repo::new();
    let file = note(&repo, &repo.root, "draft", "# Draft\n");
    let block = append(&repo, &repo.root, &file, "Result", "A result.\n");
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                &block,
                "--body-file",
                "-",
            ])
            .write_stdin("See withdrawn.example.lan for the update.\n"),
    );
    let (output, page) = render(&repo, &repo.root, &file, &["--strip-private"]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(page).unwrap();
    assert!(html.contains("Withdrawn:") && html.contains("for the update."));
    assert!(
        !html.contains("withdrawn.example.lan"),
        "notice restored the private host"
    );
}

/// Claim: a render is one static page carrying the corrected title, the
/// body, each appended block under its title and anchored by its ID, and a
/// contents list linking them. Rejects a page missing a block or its anchor.
#[test]
fn render_writes_one_page_with_contents_and_titled_blocks() {
    let repo = Repo::new();
    let file = note(
        &repo,
        &repo.root,
        "levels",
        "# Rendering levels\n\nIntro paragraph.\n\n## Layers\n\nToolkit, renderer, compositor.\n",
    );
    let first = append(
        &repo,
        &repo.root,
        &file,
        "Damage measurements",
        "Repaint fell to 1.2 ms.\n",
    );
    let second = append(
        &repo,
        &repo.root,
        &file,
        "Glyph atlas",
        "## Scale\n\nRebuilt on scale change.\n",
    );

    let (output, page) = render(&repo, &repo.root, &file, &[]);
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("rendered: {file} (2 blocks)")),
        "{stderr}"
    );
    let html = fs::read_to_string(&page).unwrap();
    assert!(html.starts_with("<!doctype html>\n"), "{html}");
    assert!(html.contains("<title>Rendering levels</title>"), "{html}");
    assert!(html.contains("<h1>Rendering levels</h1>"), "{html}");
    assert_eq!(
        html.matches("<h1>").count(),
        1,
        "the body title became a second h1"
    );
    assert!(html.contains("<h2 id=\"layers\">Layers</h2>"), "{html}");
    for (id, title) in [(&first, "Damage measurements"), (&second, "Glyph atlas")] {
        assert!(
            html.contains(&format!(
                "<section class=\"block block-evidence\" id=\"{id}\">"
            )),
            "{html}"
        );
        assert!(html.contains(&format!("<h2>{title}</h2>")), "{html}");
        assert!(
            html.contains(&format!(
                "<a href=\"#{id}\">{title} <span class=\"toc-stamp\">tester · "
            )),
            "{html}"
        );
    }
    // A block's own headings sit under its title.
    assert!(html.contains("<h3 id=\"scale\">Scale</h3>"), "{html}");
    assert!(html.contains("<a href=\"#layers\">Layers</a>"), "{html}");
}

/// Claim: nothing in an artifact's Markdown makes the page run, embed or
/// leave by an unsafe scheme: raw HTML shows as code, a `javascript:` link
/// keeps only its text, an image loads only over https, and no request the
/// page makes sends a referrer. Rejects a page that passes raw HTML or an
/// unsafe URL through.
#[test]
fn render_never_emits_active_content() {
    let repo = Repo::new();
    let file = note(
        &repo,
        &repo.root,
        "hostile",
        "# Hostile\n\n<script>alert(1)</script>\n\nInline <img src=x onerror=alert(1)> here.\n\n\
         [click](javascript:alert(1)) and [docs](https://example.com/docs).\n\n\
         ![local](file.png) ![remote](https://example.com/a.png)\n",
    );
    let (output, page) = render(&repo, &repo.root, &file, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(
        html.contains("<meta name=\"referrer\" content=\"no-referrer\">"),
        "{html}"
    );
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("<script"), "{html}");
    assert!(!lower.contains("<img src=\"x\""), "{html}");
    assert!(!lower.contains("javascript:alert"), "{html}");
    assert!(
        html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{html}"
    );
    assert!(html.contains("click"), "{html}");
    assert!(
        html.contains("<a href=\"https://example.com/docs\">docs</a>"),
        "{html}"
    );
    assert!(
        html.contains("<img src=\"https://example.com/a.png\" alt=\"remote\""),
        "{html}"
    );
    assert!(!html.contains("file.png"), "{html}");
}

/// Claim: a home path, the project checkout's own path, and a private
/// address refuse the render, naming line and text, and write nothing;
/// `--strip-private` replaces them in the page. Rejects publishing a
/// machine's layout or network.
#[test]
fn render_refuses_private_text_and_strips_it_on_request() {
    let repo = Repo::new();
    let checkout = repo.root.display().to_string();
    let file = note(
        &repo,
        &repo.root,
        "private",
        &format!(
            "# Private\n\nSee /home/someone/notes.md and {checkout}/src/main.rs.\n\nThe NAS is at 192.168.1.9 or nas.local.\n"
        ),
    );
    let (output, page) = render(&repo, &repo.root, &file, &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("line 3: local path /home/someone/notes.md"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("line 3: local path {checkout}/src/main.rs")),
        "{stderr}"
    );
    assert!(
        stderr.contains("line 5: private address 192.168.1.9"),
        "{stderr}"
    );
    assert!(
        stderr.contains("line 5: private host nas.local"),
        "{stderr}"
    );
    assert!(!page.exists(), "a refused render wrote its page");

    let (output, page) = render(&repo, &repo.root, &file, &["--strip-private"]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(!html.contains("/home/someone"), "{html}");
    assert!(!html.contains(&checkout), "{html}");
    assert!(!html.contains("192.168.1.9"), "{html}");
    assert!(html.contains("[local path]"), "{html}");
    assert!(html.contains("[private address]"), "{html}");
    assert!(html.contains("[private host]"), "{html}");
}

/// Claim: `published` records where a copy lives; an address of that
/// artifact, or of one of its blocks, written in another page links to the
/// copy, and an ID of a block on the page itself links to its anchor. The
/// URL in force shows in `pins`. Rejects a page whose addresses lead nowhere.
#[test]
fn published_copies_are_where_addresses_link() {
    let repo = Repo::new();
    let target = note(&repo, &repo.root, "target", "# Target\n");
    let target_block = append(&repo, &repo.root, &target, "Finding", "Found.\n");
    stdout(repo.arc(&repo.root).args([
        "journal",
        "published",
        &target,
        "--url",
        "https://target.example.dev/",
    ]));
    let again = stdout(repo.arc(&repo.root).args([
        "journal",
        "published",
        &target,
        "--url",
        "https://target.example.dev/",
    ]));
    assert!(again.starts_with("already recorded:"), "{again}");
    repo.arc(&repo.root)
        .args([
            "journal",
            "published",
            &target,
            "--url",
            "file:///tmp/x.html",
        ])
        .assert()
        .failure();

    let page_file = note(
        &repo,
        &repo.root,
        "citing",
        &format!("# Citing\n\nBuilds on {target} and `{target_block}`.\n"),
    );
    let own = append(&repo, &repo.root, &page_file, "Own", "Self.\n");
    append(
        &repo,
        &repo.root,
        &page_file,
        "Later",
        &format!("As {own} showed.\n"),
    );
    let (output, page) = render(&repo, &repo.root, &page_file, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(
        html.contains(&format!(
            "<a href=\"https://target.example.dev/\">{target}</a>"
        )),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<a href=\"https://target.example.dev/#{target_block}\"><code>{target_block}</code></a>"
        )),
        "{html}"
    );
    assert!(
        html.contains(&format!("<a href=\"#{own}\">{own}</a>")),
        "{html}"
    );

    stdout(repo.arc(&repo.root).args(["journal", "pin", &target]));
    let pins = json_stdout(repo.arc(&repo.root).args(["journal", "pins", "--json"]));
    assert_eq!(pins["pins"][0]["published"], "https://target.example.dev/");
    let (output, _) = render(&repo, &repo.root, &target, &[]);
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("published copy: https://target.example.dev/"));
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// Claim: `<project>::<file>` in a page links to the copy the other
/// project's journal records, and `render` reads another project's artifact
/// by the same address. Rejects links resolved against the wrong journal.
#[test]
fn qualified_addresses_link_across_projects() {
    let owner = Repo::new();
    let target = note(&owner, &owner.root, "shared", "# Shared\n");
    stdout(owner.arc(&owner.root).args([
        "journal",
        "published",
        &target,
        "--url",
        "https://shared.example.dev/",
    ]));
    let label = owner
        .root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let reader = sibling_project(&owner, "reader");
    let citing = note(
        &owner,
        &reader,
        "citing",
        &format!("# Citing\n\nSee `{label}::{target}`.\n"),
    );
    let (output, page) = render(&owner, &reader, &citing, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(
        html.contains(&format!(
            "<a href=\"https://shared.example.dev/\"><code>{label}::{target}</code></a>"
        )),
        "{html}"
    );
    let (output, page) = render(&owner, &reader, &format!("{label}::{target}"), &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(fs::read_to_string(&page)
        .unwrap()
        .contains("<h1>Shared</h1>"));
}

fn journal_dir(repo: &Repo, cwd: &Path) -> PathBuf {
    PathBuf::from(stdout(repo.arc(cwd).args(["journal", "dir"])).trim())
}

/// Claim: `--json` renders every address in one run, in order: the
/// stylesheet once, then per page its journal, file, title, kind, block
/// count, the sha256 and length of the body as read, and its HTML. An address
/// that fails carries its error, the others still render, and the run exits
/// 16. Several addresses without `--json` refuse. Rejects a batch that stops
/// at the first failure, or a digest of anything but the body.
#[test]
fn several_addresses_render_in_one_json_document() {
    let owner = Repo::new();
    let first = note(&owner, &owner.root, "first", "# First\n\nOne.\n");
    append(&owner, &owner.root, &first, "Later", "Two.\n");
    let reader = sibling_project(&owner, "reader");
    let second = note(&owner, &reader, "second", "# Second\n\nThree.\n");
    let owner_dir = journal_dir(&owner, &owner.root);
    let reader_dir = journal_dir(&owner, &reader);
    let addresses = [
        format!("{}::{first}", owner_dir.display()),
        format!("{}::20260101T000000Z-gone-note.md", owner_dir.display()),
        format!("{}::{second}", reader_dir.display()),
    ];

    let output = owner
        .arc(&owner.root)
        .args(["journal", "render", "--json"])
        .args(&addresses)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(16), "{output:?}");
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["schema"], "arc-journal-render/1");
    assert!(document["style"]
        .as_str()
        .unwrap()
        .contains(".block-header"));
    let pages = document["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 3);

    let body = fs::read(owner_dir.join(&first)).unwrap();
    assert_eq!(pages[0]["address"], addresses[0]);
    assert_eq!(pages[0]["file"], first);
    assert_eq!(pages[0]["title"], "First");
    assert_eq!(pages[0]["kind"], "note");
    assert_eq!(pages[0]["blocks"], 1);
    assert_eq!(pages[0]["sha256"], hex::encode(Sha256::digest(&body)));
    assert_eq!(pages[0]["bytes"], body.len());
    assert_eq!(pages[0]["published"], serde_json::Value::Null);
    let html = pages[0]["html"].as_str().unwrap();
    assert!(html.starts_with("<!doctype html>"), "{html}");
    assert!(html.contains("<h2>Later</h2>"), "{html}");

    assert_eq!(pages[1]["address"], addresses[1]);
    assert!(pages[1]["html"].is_null(), "{}", pages[1]);
    assert!(
        pages[1]["error"]
            .as_str()
            .unwrap()
            .contains("20260101T000000Z-gone-note.md"),
        "{}",
        pages[1]
    );

    assert_eq!(pages[2]["file"], second);
    assert_eq!(
        pages[2]["journal_dir"],
        reader_dir.display().to_string(),
        "{}",
        pages[2]
    );
    assert!(pages[2]["html"]
        .as_str()
        .unwrap()
        .contains("<h1>Second</h1>"));

    owner
        .arc(&owner.root)
        .args(["journal", "render", &first, &first])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "several addresses render only with --json",
        ));
}

/// Claim: `--fragment` is the page's markup alone, header, contents and
/// text, without the document shell, the stylesheet, or the footer that
/// dates the render, so a host page supplies those and the same journal
/// gives the same bytes. Rejects a fragment carrying a shell, a style, or
/// the render date.
#[test]
fn a_fragment_is_the_markup_without_shell_style_or_date() {
    let repo = Repo::new();
    let file = note(
        &repo,
        &repo.root,
        "fragment",
        "# Fragment\n\n## One\n\nText.\n\n## Two\n\nMore.\n",
    );
    let (output, page) = render(&repo, &repo.root, &file, &["--fragment"]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(
        html.starts_with("<header class=\"page-header\" id=\"top\">"),
        "{html}"
    );
    assert!(html.contains("<details class=\"contents\""), "{html}");
    assert!(html.contains("<main>"), "{html}");
    for shell in [
        "<!doctype",
        "<html",
        "<head>",
        "<style",
        "<body",
        "page-footer",
        "Rendered by arc",
    ] {
        assert!(!html.contains(shell), "{shell} in {html}");
    }
}

/// Claim: `--keep-private` renders private text as written and counts it,
/// for a page that stays on its owner's network; it cannot be combined with
/// `--strip-private`, and under `--json` without either a page holding
/// private text is an error entry naming it. Rejects a keep mode that still
/// refuses or strips.
#[test]
fn keep_private_renders_private_text_as_written() {
    let repo = Repo::new();
    let file = note(
        &repo,
        &repo.root,
        "lan",
        "# LAN\n\nThe NAS is at 192.168.1.9, notes in /home/someone/nas.md.\n",
    );
    let (output, page) = render(&repo, &repo.root, &file, &["--keep-private"]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(html.contains("192.168.1.9"), "{html}");
    assert!(html.contains("/home/someone/nas.md"), "{html}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("2 private stretches kept"),
        "{output:?}"
    );

    let (output, _) = render(
        &repo,
        &repo.root,
        &file,
        &["--keep-private", "--strip-private"],
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");

    let output = repo
        .arc(&repo.root)
        .args(["journal", "render", "--json", &file])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(16), "{output:?}");
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = document["pages"][0]["error"].as_str().unwrap();
    assert!(error.contains("private address 192.168.1.9"), "{error}");

    let kept = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "render",
        "--json",
        "--keep-private",
        &file,
    ]));
    assert_eq!(kept["pages"][0]["private_stretches"], 2);
}

/// Claim: on a narrow screen the contents list starts open when it has at
/// most eight entries, and folded under a summary naming its length when it
/// has more, so a long page's text comes first on a phone. Rejects a long
/// list that starts open, or a short one that starts folded.
#[test]
fn a_long_contents_list_starts_folded() {
    let repo = Repo::new();
    let sections = |count: usize| {
        (1..=count)
            .map(|n| format!("## Section {n}\n\nText {n}.\n\n"))
            .collect::<String>()
    };
    for (topic, count, open) in [("eight", 8, true), ("nine", 9, false)] {
        let file = note(
            &repo,
            &repo.root,
            topic,
            &format!("# {topic}\n\n{}", sections(count)),
        );
        let (output, page) = render(&repo, &repo.root, &file, &[]);
        assert!(output.status.success(), "{output:?}");
        let html = fs::read_to_string(&page).unwrap();
        let details = if open {
            "<details class=\"contents\" id=\"contents\" open>"
        } else {
            "<details class=\"contents\" id=\"contents\">"
        };
        assert!(html.contains(details), "{topic}: {html}");
        assert!(
            html.contains(&format!(
                "<summary><h2>Contents</h2> <span class=\"toc-count\">{count} entries</span></summary>"
            )),
            "{topic}: {html}"
        );
    }
}

/// Claim: an untitled appended block whose first non-blank line is a Markdown
/// heading uses that heading text as its block title (and `last_block.title` in
/// pin rows) and omits that heading line from the rendered block body so there
/// is no duplicate heading; recorded and corrected titles still win, and
/// privacy checks still inspect the extracted heading.
#[test]
fn untitled_block_opening_heading_titles_block_without_duplicating_and_respects_recorded_titles() {
    let repo = Repo::new();
    let file = note(
        &repo,
        &repo.root,
        "levels-untitled",
        "# Rendering levels\n\nIntro paragraph.\n",
    );

    // Append an untitled block opening on `## Heading` after a leading blank line.
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "append", &file, "--body-file", "-"])
            .write_stdin(
                "\n## Native route in full\n\nMeasured 1.2 ms.\n\n### Subdetail\n\nDetails.\n",
            ),
    );
    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let untitled_id = journal_event_log(&dir)
        .iter()
        .rev()
        .find(|event| event["event"] == "evidence")
        .and_then(|event| event["evidence_id"].as_str())
        .unwrap()
        .to_string();

    // Pin row `last_block.title` picks up the opening heading fallback.
    repo.arc(&repo.root)
        .args(["journal", "pin", &file, "--reason", "Reference"])
        .assert()
        .success();
    let pins = json_stdout(repo.arc(&repo.root).args(["journal", "pins", "--json"]));
    assert_eq!(
        pins["pins"][0]["last_block"]["title"], "Native route in full",
        "{pins}"
    );

    // Append a recorded-title block whose body also opens with `## Heading`.
    let titled_id = append(
        &repo,
        &repo.root,
        &file,
        "Recorded title",
        "## Body heading\n\nKept in body.\n",
    );

    let (output, page) = render(&repo, &repo.root, &file, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();

    // Untitled block carries its opening heading in h2 and contents once,
    // without repeating it inside the block body.
    assert!(
        html.contains(&format!(
            "<a href=\"#{untitled_id}\">Native route in full <span class=\"toc-stamp\">"
        )),
        "{html}"
    );
    assert!(html.contains("<h2>Native route in full</h2>"), "{html}");
    assert_eq!(
        html.matches("Native route in full").count(),
        2,
        "expected heading only in TOC and block h2, not duplicated in body:\n{html}"
    );
    assert!(html.contains("Measured 1.2 ms."), "{html}");
    assert!(
        html.contains("<h4 id=\"subdetail\">Subdetail</h4>"),
        "{html}"
    );

    // Recorded title wins and keeps the body's opening heading inside the body.
    assert!(
        html.contains(&format!(
            "<a href=\"#{titled_id}\">Recorded title <span class=\"toc-stamp\">"
        )),
        "{html}"
    );
    assert!(html.contains("<h2>Recorded title</h2>"), "{html}");
    assert!(
        html.contains("<h3 id=\"body-heading\">Body heading</h3>"),
        "{html}"
    );

    // Correcting the untitled block's title overrides the fallback heading and
    // leaves the body's opening heading in the rendered body.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "correct",
        &file,
        "--target",
        &untitled_id,
        "--field",
        "title",
        "--value",
        "Corrected title",
    ]));
    let (output, page) = render(&repo, &repo.root, &file, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(html.contains("<h2>Corrected title</h2>"), "{html}");
    assert!(
        html.contains("<h3 id=\"native-route-in-full\">Native route in full</h3>"),
        "{html}"
    );

    // Privacy scanning still inspects an untitled block's extracted heading.
    let priv_file = note(&repo, &repo.root, "priv-heading", "# Privacy check\n");
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "append", &priv_file, "--body-file", "-"])
            .write_stdin("## Reach nas.local directly\n\nSafe body.\n"),
    );
    let (refused, _) = render(&repo, &repo.root, &priv_file, &[]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("nas.local"), "{stderr}");

    let (stripped, page) = render(&repo, &repo.root, &priv_file, &["--strip-private"]);
    assert!(stripped.status.success(), "{stripped:?}");
    let html = fs::read_to_string(&page).unwrap();
    assert!(
        html.contains("<h2>Reach [private host] directly</h2>"),
        "{html}"
    );
    assert!(!html.contains("nas.local"), "{html}");
}

/// Claim: `arc journal questions --html` renders static, script-free,
/// T3-embeddable HTML ballots (with immutable `1..N` slots under `--handle`,
/// zero slots when unanchored), honors fail-closed privacy (`Refuse` by default,
/// `--strip-private`, `--keep-private`), escapes HTML special characters, and
/// refuses invalid flag combinations.
#[test]
fn ob2_html_ballot_rendering_and_privacy() {
    let repo = Repo::new();
    let disc = PathBuf::from(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "note",
                    "ballot-html",
                    "--kind",
                    "discussion",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Ballot HTML discussion\n"),
        )
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    let journal_dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let pose = |placement: &str, options: &[&str], body: &str| -> String {
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["journal", "question", &disc, "--placement", placement]);
        for opt in options {
            cmd.args(["--option", opt]);
        }
        cmd.args(["--body-file", "-"])
            .write_stdin(body.to_string())
            .assert()
            .success();
        journal_event_log(&journal_dir)
            .iter()
            .rev()
            .find(|e| e["event"] == "question" && e["file"].as_str() == Some(&disc))
            .and_then(|e| e["question_id"].as_str())
            .unwrap()
            .to_string()
    };

    // Slot 1: will be settled via an offered option, with argued positions and consensus suggestions.
    let q1 = pose("closing", &["alpha", "beta"], "Choose primary route?\n");
    // Slot 2: stays open, carries a private local path, split suggestions, and a same-journal waiter.
    let q2 = pose(
        "opening",
        &["index", "ignore"],
        "Should we read /home/alice/secret/file.rs?\n",
    );
    // Slot 3: stays open, carries HTML special characters in heading and options.
    let q3 = pose(
        "closing",
        &["safe & \"quoted\"", "<script>alert(1)</script>"],
        "Handle <script>alert(1)</script> & \"quotes\"?\n",
    );
    // Slot 4: will be settled off-menu via `--other`.
    let q4 = pose("closing", &["yes", "no"], "Pick fallback policy?\n");

    // Argue positions on q1 and q2 so argued-branch counts are non-zero.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--question",
            &q1,
            "--option",
            "alpha",
            "--body-file",
            "-",
        ])
        .write_stdin("Alpha is simpler.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--question",
            &q2,
            "--option",
            "index",
            "--body-file",
            "-",
        ])
        .write_stdin("Index keeps lookup fast.\n")
        .assert()
        .success();

    // Consensus suggestions on q1; split suggestions on q2.
    for (q, opt, reason) in [
        (&q1, "alpha", "Simpler."),
        (&q1, "alpha", "Agreed."),
        (&q2, "index", "Fast."),
        (&q2, "ignore", "Safer."),
    ] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "suggest",
                &disc,
                "--question",
                q,
                "--option",
                opt,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("{reason}\n"))
            .assert()
            .success();
    }

    // Attach a same-journal progress waiter on q2.
    let series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "ballot-html-work",
        "--title",
        "Ballot HTML work",
        "--item",
        "Render ballot cards",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args(["progress", "wait", &series, "i1", &disc, "--question", &q2])
        .assert()
        .success();

    // Deliver all four questions under handle `b1` in slot order 1..4.
    for q in [&q1, &q2, &q3, &q4] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "delivered",
                &disc,
                "--question",
                q,
                "--to",
                "person",
                "--handle",
                "b1",
            ])
            .assert()
            .success();
    }

    // Settle slot 1 (alpha) and slot 4 (off-menu other).
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &disc,
            "--question",
            &q1,
            "--option",
            "alpha",
            "--body-file",
            "-",
        ])
        .write_stdin("Take alpha.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &disc,
            "--question",
            &q4,
            "--other",
            "defer & revisit",
            "--body-file",
            "-",
        ])
        .write_stdin("Revisit after telemetry.\n")
        .assert()
        .success();

    // 1. Partially answered ballot with `--handle b1 --html --keep-private`.
    let kept = repo
        .arc(&repo.root)
        .args([
            "journal",
            "questions",
            "--handle",
            "b1",
            "--html",
            "--keep-private",
        ])
        .output()
        .unwrap();
    assert!(kept.status.success(), "{kept:?}");
    let kept_html = String::from_utf8_lossy(&kept.stdout);
    let kept_err = String::from_utf8_lossy(&kept.stderr);
    assert!(kept_html.starts_with("<!DOCTYPE html>\n"), "{kept_html}");
    assert!(kept_html.contains("2 of 4 answered"), "{kept_html}");
    for slot in 1..=4 {
        assert!(
            kept_html.contains(&format!("<span class=\"arc-ballot-slot\">{slot}</span>")),
            "missing slot {slot}:\n{kept_html}"
        );
    }
    assert!(
        kept_html.contains("arc-ballot-status-answered"),
        "{kept_html}"
    );
    assert!(kept_html.contains("arc-ballot-status-open"), "{kept_html}");
    assert!(
        kept_html.contains("<span class=\"arc-ballot-option-key\">a)</span>"),
        "{kept_html}"
    );
    assert!(
        kept_html.contains("<span class=\"arc-ballot-option-key\">b)</span>"),
        "{kept_html}"
    );
    assert!(kept_html.contains("1 argued"), "{kept_html}");
    assert!(kept_html.contains("0 argued"), "{kept_html}");
    assert!(
        kept_html.contains("consensus on <strong>alpha</strong> (2)"),
        "{kept_html}"
    );
    assert!(
        kept_html.contains("split (index 1, ignore 1)"),
        "{kept_html}"
    );
    assert!(kept_html.contains("ballot-html-work:i1"), "{kept_html}");
    assert!(kept_html.contains("Render ballot cards"), "{kept_html}");
    assert!(kept_html.contains("Answered (other):"), "{kept_html}");
    assert!(kept_html.contains("defer &amp; revisit"), "{kept_html}");
    assert!(
        kept_html.contains("/home/alice/secret/file.rs"),
        "{kept_html}"
    );
    assert!(
        kept_err.contains("kept 1 private stretch"),
        "expected kept private stretch count on stderr, got: {kept_err:?}"
    );
    // HTML special characters are escaped and never emitted raw.
    assert!(
        kept_html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{kept_html}"
    );
    assert!(
        kept_html.contains("safe &amp; &quot;quoted&quot;"),
        "{kept_html}"
    );
    assert!(
        !kept_html.to_ascii_lowercase().contains("<script"),
        "{kept_html}"
    );

    // 2. Default `--handle b1 --html` refuses fail-closed and writes zero bytes to `--out`.
    let refused_path = repo.home.join("refused-ballot.html");
    let _ = fs::remove_file(&refused_path);
    let refused = repo
        .arc(&repo.root)
        .args([
            "journal",
            "questions",
            "--handle",
            "b1",
            "--html",
            "--out",
            refused_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        refused.stdout.is_empty(),
        "refusal must write zero bytes to stdout"
    );
    assert!(!refused_path.exists(), "refusal must not create --out file");
    let refused_err = String::from_utf8_lossy(&refused.stderr);
    assert!(
        refused_err.contains("/home/alice/secret/file.rs"),
        "{refused_err}"
    );
    assert!(refused_err.contains("--strip-private"), "{refused_err}");
    assert!(refused_err.contains("--keep-private"), "{refused_err}");

    // 3. `--strip-private --out <path>` replaces private text with `[local path]` and writes HTML.
    let stripped_path = repo.home.join("stripped-ballot.html");
    let _ = fs::remove_file(&stripped_path);
    let stripped = repo
        .arc(&repo.root)
        .args([
            "journal",
            "questions",
            "--handle",
            "b1",
            "--html",
            "--strip-private",
            "--out",
            stripped_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(stripped.status.success(), "{stripped:?}");
    assert!(
        stripped.stdout.is_empty(),
        "--out must not print HTML to stdout"
    );
    let stripped_err = String::from_utf8_lossy(&stripped.stderr);
    assert!(
        stripped_err.contains("replaced 1 private stretch"),
        "{stripped_err}"
    );
    let stripped_html = fs::read_to_string(&stripped_path).unwrap();
    assert!(stripped_html.contains("[local path]"), "{stripped_html}");
    assert!(
        !stripped_html.contains("/home/alice/secret/file.rs"),
        "{stripped_html}"
    );

    // 4. `--fragment` omits document wrapper and obeys strict T3 embeddable CSS rules.
    let frag = repo
        .arc(&repo.root)
        .args([
            "journal",
            "questions",
            "--handle",
            "b1",
            "--html",
            "--fragment",
            "--keep-private",
        ])
        .output()
        .unwrap();
    assert!(frag.status.success(), "{frag:?}");
    let frag_html = String::from_utf8_lossy(&frag.stdout);
    let frag_lower = frag_html.to_ascii_lowercase();
    assert!(frag_html.starts_with("<style>\n"), "{frag_html}");
    assert!(
        frag_html.contains("<div class=\"arc-ballot\">"),
        "{frag_html}"
    );
    for forbidden_wrapper in ["<!doctype", "<html", "<head", "<body"] {
        assert!(
            !frag_lower.contains(forbidden_wrapper),
            "fragment must omit {forbidden_wrapper}:\n{frag_html}"
        );
    }
    for forbidden_active in [
        "<script",
        "<iframe",
        "<form",
        "<object",
        "<embed",
        "<input",
        "http-equiv",
    ] {
        assert!(
            !frag_lower.contains(forbidden_active),
            "fragment must omit {forbidden_active}:\n{frag_html}"
        );
    }
    let style_block = frag_html
        .split("<style>\n")
        .nth(1)
        .and_then(|rest| rest.split("</style>").next())
        .expect("fragment style block");
    let style_lower = style_block.to_ascii_lowercase();
    assert!(
        !style_lower.contains("html"),
        "CSS must not target html:\n{style_block}"
    );
    assert!(
        !style_lower.contains("body"),
        "CSS must not target body:\n{style_block}"
    );
    assert!(
        !style_lower.contains("vh"),
        "CSS must not use vh units:\n{style_block}"
    );
    assert!(
        !style_lower.contains("height: 100%") && !style_lower.contains("height:100%"),
        "CSS must not use height: 100%:\n{style_block}"
    );
    let root_rule = style_block
        .split(".arc-ballot {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect(".arc-ballot CSS rule");
    for prop in ["background", "border", "padding"] {
        assert!(
            !root_rule
                .lines()
                .any(|line| line.trim_start().starts_with(prop)),
            ".arc-ballot must not set {prop}:\n{root_rule}"
        );
    }
    for var in [
        "--card",
        "--foreground",
        "--border",
        "--radius",
        "--font-sans",
        "--font-mono",
    ] {
        assert!(style_block.contains(var), "CSS missing T3 var {var}");
    }

    // 5. Unanchored `arc journal questions --html --keep-private` omits slot numbers.
    let open = repo
        .arc(&repo.root)
        .args(["journal", "questions", "--html", "--keep-private"])
        .output()
        .unwrap();
    assert!(open.status.success(), "{open:?}");
    let open_html = String::from_utf8_lossy(&open.stdout);
    assert!(
        !open_html.contains("class=\"arc-ballot-slot\""),
        "{open_html}"
    );
    assert!(
        !open_html.contains("class=\"arc-ballot-hint\""),
        "{open_html}"
    );
    assert!(open_html.contains("Open Questions"), "{open_html}");
    assert!(open_html.contains(&q2), "{open_html}");
    assert!(open_html.contains(&q3), "{open_html}");
    assert!(
        !open_html.contains(&q1),
        "answered q1 must not appear in open queue:\n{open_html}"
    );
    assert!(
        !open_html.contains(&q4),
        "answered q4 must not appear in open queue:\n{open_html}"
    );

    // 6. Invalid flag combinations are cleanly refused.
    let dummy_out = repo.home.join("never.html");
    for bad_args in [
        vec!["journal", "questions", "--html", "--json"],
        vec!["journal", "questions", "--fragment"],
        vec!["journal", "questions", "--out", dummy_out.to_str().unwrap()],
        vec!["journal", "questions", "--strip-private"],
        vec!["journal", "questions", "--keep-private"],
        vec![
            "journal",
            "questions",
            "--html",
            "--strip-private",
            "--keep-private",
        ],
    ] {
        let out = repo.arc(&repo.root).args(&bad_args).output().unwrap();
        assert!(
            !out.status.success(),
            "expected refusal for {bad_args:?}, got success"
        );
    }
    assert!(!dummy_out.exists());
}

/// Claim: rendered discussion pages display typed acceptances with an in-page
/// anchor link to the accepted position and its revision prefix, surface
/// `Agreed on <id>` in the page header when active, and mark stale acceptances
/// inactive when the accepted position is later edited.
#[test]
fn rendered_discussion_page_shows_active_and_stale_acceptances() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "page-accept",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Page acceptance\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Keep the page static.\n")
        .assert()
        .success();
    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let pos1 = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rev()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--accepts",
            &pos1,
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Looks good, watch mobile spacing.\n")
        .assert()
        .success();

    let out_active = repo.home.join("active-accept.html");
    repo.arc(&repo.root)
        .args([
            "journal",
            "render",
            &file,
            "--out",
            out_active.to_str().unwrap(),
        ])
        .assert()
        .success();
    let html_active = fs::read_to_string(&out_active).unwrap();
    assert!(
        html_active.contains(&format!("Agreed on {pos1}")),
        "{html_active}"
    );
    assert!(
        html_active.contains(&format!(
            "<p class=\"block-acceptance\">Accepts <a href=\"#{pos1}\"><code>{pos1}</code></a>"
        )),
        "{html_active}"
    );
    assert!(
        html_active.contains("Looks good, watch mobile spacing."),
        "{html_active}"
    );

    // Edit pos1 via redact -> page must mark the acceptance inactive and drop `Agreed on`.
    repo.arc(&repo.root)
        .args([
            "journal",
            "redact",
            &file,
            "--replace",
            "Keep the page static.",
            "--with",
            "Keep the page static and compact.",
            "--reason",
            "clarify wording",
        ])
        .assert()
        .success();
    let out_stale = repo.home.join("stale-accept.html");
    repo.arc(&repo.root)
        .args([
            "journal",
            "render",
            &file,
            "--out",
            out_stale.to_str().unwrap(),
        ])
        .assert()
        .success();
    let html_stale = fs::read_to_string(&out_stale).unwrap();
    assert!(
        !html_stale.contains(&format!("Agreed on {pos1}")),
        "{html_stale}"
    );
    assert!(
        html_stale.contains("block-acceptance-inactive")
            && html_stale.contains("(inactive: target-edited)"),
        "{html_stale}"
    );
}

/// Claim: `journal render` renders a `.decision-basis` summary block on both
/// the decision page and the consumed discussion page (showing basis, accepted
/// revision, rounds, operative scope, authority, proposer, and corrections),
/// while omitting `.decision-basis` on legacy decisions.
#[test]
fn journal_page_renders_decision_basis_on_decision_and_consumed_discussion() {
    let repo = Repo::new();
    let disc = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "note",
                    "page-basis",
                    "--kind",
                    "discussion",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Page basis\n\nDebate scope.\n"),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .env("ARC_ACTOR", "opus-proposer")
        .write_stdin("Keep scope bounded to planning.\n")
        .assert()
        .success();

    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let pos1 = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rev()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "position", &disc, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .success();

    let decision = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "--actor",
                    "lead-agent",
                    "--on-behalf-of",
                    "operator-alice",
                    "journal",
                    "decision",
                    "page-basis-verdict",
                    "--resolves",
                    &disc,
                    "--basis",
                    "agreed",
                    "--rounds",
                    "2",
                    "--scope",
                    "plan-only",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Page basis verdict\n\nPlanning only.\n"),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &disc,
            "--outcome",
            "done",
            "--decision",
            &decision,
        ])
        .assert()
        .success();

    let dec_html_path = repo.home.join("decision-basis.html");
    repo.arc(&repo.root)
        .args([
            "journal",
            "render",
            &decision,
            "--out",
            dec_html_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let dec_html = fs::read_to_string(&dec_html_path).unwrap();
    assert!(
        dec_html.contains("class=\"decision-basis\"")
            && dec_html.contains("Basis: agreed")
            && dec_html.contains("Scope: plan-only")
            && dec_html.contains(&pos1)
            && dec_html.contains("on behalf of operator-alice")
            && dec_html.contains("<dt>Proposer</dt>"),
        "{dec_html}"
    );

    let disc_html_path = repo.home.join("discussion-basis.html");
    repo.arc(&repo.root)
        .args([
            "journal",
            "render",
            &disc,
            "--out",
            disc_html_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let disc_html = fs::read_to_string(&disc_html_path).unwrap();
    assert!(
        disc_html.contains("class=\"decision-basis\"")
            && disc_html.contains("Basis: agreed")
            && disc_html.contains("Scope: plan-only")
            && disc_html.contains(&format!("href=\"#{pos1}\"")),
        "{disc_html}"
    );

    // Legacy decision omits `.decision-basis`.
    let legacy = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "decision", "legacy-page", "--body-file", "-"])
                .write_stdin("# Legacy decision\n\nNo typed basis.\n"),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();
    let legacy_html_path = repo.home.join("legacy-decision.html");
    repo.arc(&repo.root)
        .args([
            "journal",
            "render",
            &legacy,
            "--out",
            legacy_html_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let legacy_html = fs::read_to_string(&legacy_html_path).unwrap();
    assert!(
        !legacy_html.contains("class=\"decision-basis\""),
        "{legacy_html}"
    );
}

#[test]
fn rendered_position_pages_preserve_missing_model_authors_delegation_and_bare_headings() {
    let repo = Repo::new();
    // Plan with a planned route (negative control) that also collects positions.
    let plan = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "plan",
                    "page-author-plan",
                    "--planned-by",
                    r#"{"harness":"codex","model":"gpt-planned-only#xhigh"}"#,
                    "--body-file",
                    "-",
                ])
                .write_stdin(
                    "# Page Author Plan\n\nPlanned route: codex:gpt-planned-only#xhigh.\n",
                ),
        )
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    // 1. Lead position with missing model (no-recording).
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "lead-carol")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-carol")
        .args([
            "journal",
            "position",
            &plan,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Lead argument without model.\n")
        .assert()
        .success();

    // 2. Delegated position with missing model.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "lead-carol")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-lead")
        .args([
            "journal",
            "position",
            &plan,
            "--on-behalf-of",
            "claude:sess-delegated",
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .write_stdin("Delegated argument without model.\n")
        .assert()
        .success();

    // 3. Historical position whose Markdown heading carried ONLY a bare timestamp,
    //    while events.jsonl recorded actor, harness, session, and unresolved verdict.
    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let bare_id = "pos-01m55h7bxagggdkbcph8zwvweg";
    let mut body = fs::read_to_string(dir.join(&plan)).unwrap();
    body.push_str(&format!(
        "\n### Position {bare_id} (2026-10-17T18:15:43Z)\n\nPosition: against\nHistorical bare heading.\n"
    ));
    fs::write(dir.join(&plan), body).unwrap();
    let mut log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    log.push_str(&format!(
        "{}\n",
        serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-10-17T18:15:43Z",
            "harness": "claude",
            "session": "sess-historical",
            "actor": "hist-dave",
            "session_resolution": "unresolved",
            "session_resolution_reason": "subagent lineage unreadable",
            "topic": "page-author-plan",
            "event": "position",
            "file": plan,
            "position_id": bare_id,
            "stance": "against"
        })
    ));
    fs::write(dir.join("events.jsonl"), log).unwrap();

    // Consume/close the artifact into cold archive and render it from cold archive too.
    repo.arc(&repo.root)
        .args(["journal", "consume", &plan, "--outcome", "done"])
        .assert()
        .success();

    let (output, page_path) = render(&repo, &repo.root, &plan, &[]);
    assert!(output.status.success(), "{output:?}");
    let html = fs::read_to_string(page_path).unwrap();

    assert!(
        html.contains("lead-carol via codex/sess-carol") && html.contains("no-recording"),
        "{html}"
    );
    assert!(
        html.contains("claude:sess-delegated (filed by lead-carol via claude/sess-lead)"),
        "{html}"
    );
    assert!(
        html.contains("hist-dave via claude/sess-historical")
            && html.contains("session unresolved: subagent lineage unreadable")
            && html.contains("2026-10-17T18:15:43Z"),
        "bare timestamp heading must recover proven author from events.jsonl: {html}"
    );
    // Negative control: every block-stamp must NOT show the planned route as author.
    for chunk in html.split("<span class=\"block-stamp\">").skip(1) {
        let stamp = chunk.split("</span>").next().unwrap_or("");
        assert!(
            !stamp.contains("gpt-planned-only"),
            "planned route leaked into position author stamp: {stamp}"
        );
    }
}
