use super::common::*;

const SONNET_AUTHOR: &str = "claude:claude-sonnet-5-5#high";
const SOL_AUTHOR: &str = "codex:gpt-6-sol#medium";
const OPUS_READ: &str = "claude-opus-5-5#xhigh";
const ASTRA_READ: &str = "gpt-6-astra#xhigh";
const FRONTIER_TIER: i64 = 3;

/// A stand-in `agent-routing` that answers fixed `agent-routing-frontier/1`
/// documents: one file per author and one per read, both under one directory.
/// It records every call it receives.
struct FakeRouting {
    dir: PathBuf,
}

fn file_key(coordinate: &str) -> String {
    coordinate.replace('#', "_")
}

impl FakeRouting {
    fn new(repo: &Repo) -> FakeRouting {
        let dir = repo.home.join("fake-routing");
        fs::create_dir_all(dir.join("bin")).unwrap();
        let script = dir.join("bin/agent-routing");
        fs::write(
            &script,
            r#"#!/bin/sh
d="$FAKE_ROUTING_DIR"
[ "$1" = frontier ] || exit 2
shift
author=
reads=
while [ $# -gt 0 ]; do
  case "$1" in
    --author) author=$2; shift 2 ;;
    --reads)
      shift
      while [ $# -gt 0 ] && [ "${1#--}" = "$1" ]; do reads="$reads $1"; shift; done ;;
    *) shift ;;
  esac
done
echo "$author$reads" >> "$d/calls"
[ -f "$d/fail" ] && exit 3
a=$(printf %s "$author" | tr '#' _)
if [ ! -f "$d/author-$a.json" ]; then
  echo '{"coordinate":"x","kind":"unknown-coordinate","message":"m","role":"author","schema":"agent-routing-refusal/1"}' >&2
  exit 1
fi
for r in $reads; do
  k=$(printf %s "$r" | tr '#' _)
  if [ ! -f "$d/read-$a-$k.json" ] && [ ! -f "$d/read-$k.json" ]; then
    echo '{"coordinate":"x","kind":"unknown-coordinate","message":"m","role":"reviewer","schema":"agent-routing-refusal/1"}' >&2
    exit 1
  fi
done
cat "$d/author-$a.json"
sep=
for r in $reads; do
  k=$(printf %s "$r" | tr '#' _)
  p="$d/read-$a-$k.json"
  [ -f "$p" ] || p="$d/read-$k.json"
  printf %s "$sep"; cat "$p"; sep=,
done
printf ']}'
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        fs::set_permissions(&script, permissions).unwrap();
        FakeRouting { dir }
    }

    /// An author answered with a frontier at `tier`, status `frontier`.
    fn author(&self, coordinate: &str, tier: i64) -> &Self {
        self.author_with_status(coordinate, "frontier", Some(tier))
    }

    fn author_with_status(&self, coordinate: &str, status: &str, tier: Option<i64>) -> &Self {
        let frontier = tier.map_or("null".to_string(), |tier| {
            format!("{{\"review_tier\":{tier},\"seats\":[]}}")
        });
        fs::write(
            self.dir
                .join(format!("author-{}.json", file_key(model_of(coordinate)))),
            format!(
                "{{\"schema\":\"agent-routing-frontier/1\",\"status\":\"{status}\",\
                 \"route_version\":\"r1\",\"frontier\":{frontier},\"reads\":["
            ),
        )
        .unwrap();
        self
    }

    /// A read as routing assesses it: independence, tier and standing.
    fn read(&self, coordinate: &str, eligible: bool, tier: i64, standing: &str) -> &Self {
        self.read_file(
            &format!("read-{}.json", file_key(coordinate)),
            eligible,
            tier,
            standing,
        )
    }

    /// The same, for one author's answer only.
    fn read_for(
        &self,
        author: &str,
        coordinate: &str,
        eligible: bool,
        tier: i64,
        standing: &str,
    ) -> &Self {
        self.read_file(
            &format!(
                "read-{}-{}.json",
                file_key(model_of(author)),
                file_key(coordinate)
            ),
            eligible,
            tier,
            standing,
        )
    }

    fn read_file(&self, name: &str, eligible: bool, tier: i64, standing: &str) -> &Self {
        let (independence, qualifiers) = if eligible {
            ("eligible", "[]")
        } else {
            ("ineligible", "[\"same-family\"]")
        };
        fs::write(
            self.dir.join(name),
            format!(
                "{{\"standing\":\"{standing}\",\"assessment\":{{\"independence\":\"{independence}\",\
                 \"qualifiers\":{qualifiers},\"reviewer\":{{\"model\":\"m\",\"review_tier\":{tier}}},\
                 \"route_version\":\"r1\",\"schema\":\"agent-routing-assessment/1\"}}}}"
            ),
        )
        .unwrap();
        self
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.dir.join("bin").display())
    }

    fn arc(&self, repo: &Repo, cwd: &Path) -> AssertCommand {
        let mut cmd = repo.arc(cwd);
        cmd.env("PATH", self.path())
            .env("FAKE_ROUTING_DIR", &self.dir);
        cmd
    }
}

/// The model a role value names, with its effort and without its harness.
fn model_of(coordinate: &str) -> &str {
    coordinate
        .split_once(':')
        .map_or(coordinate, |(_, rest)| rest)
}

/// A repository whose policy declares one dangerous path.
fn repo_with_danger() -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[danger]\npaths = [\"danger/**\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

/// What one integrated change is made of.
struct Spec<'a> {
    slug: &'a str,
    /// Path and content of the one file the change adds.
    file: (&'a str, &'a str),
    /// `Implemented-by` values on the change's commit.
    authors: &'a [&'a str],
    /// Models of the approving reads, one reviewer each.
    reads: &'a [&'a str],
}

fn integrate(repo: &Repo, spec: &Spec) -> String {
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", spec.slug])));
    let worktree = repo
        .home
        .join(".worktrees")
        .join(format!("repo-{}", spec.slug));
    let mut message = format!("feat: {}\n", spec.slug);
    for author in spec.authors {
        message.push_str(&format!("\nImplemented-by: {author}"));
    }
    let path = worktree.join(spec.file.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, spec.file.1).unwrap();
    git(&worktree, &["add", "."]);
    git(&worktree, &["commit", "-m", &message]);
    stdout(repo.arc(&worktree).args(["snapshot", spec.slug]));
    for (index, model) in spec.reads.iter().enumerate() {
        stdout(
            repo.arc(&repo.root)
                .env("ARC_ACTOR", format!("reviewer-{index}"))
                .args([
                    "--model",
                    model,
                    "review",
                    spec.slug,
                    "--verdict",
                    "approved",
                ]),
        );
    }
    // Nobody read a change that holds no approval, so it integrates owing one.
    if spec.reads.is_empty() {
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", spec.slug, "--debt", "nobody read it"]),
        );
    } else {
        stdout(repo.arc(&repo.root).args(["integrate", spec.slug]));
    }
    change
}

fn change(slug: &str, reads: &'static [&'static str]) -> Spec<'static> {
    Spec {
        slug: Box::leak(slug.to_string().into_boxed_str()),
        file: (
            Box::leak(format!("{slug}.txt").into_boxed_str()),
            "one\ntwo\nthree\n",
        ),
        authors: &[SONNET_AUTHOR],
        reads,
    }
}

fn assurance(fake: &FakeRouting, repo: &Repo, extra: &[&str]) -> serde_json::Value {
    json_stdout(
        fake.arc(repo, &repo.root)
            .args(["query", "--assurance", "--json"])
            .args(extra),
    )
}

fn row<'a>(report: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    report["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == id)
        .unwrap_or_else(|| panic!("no row for {id} in {report}"))
}

fn standing(report: &serde_json::Value, id: &str) -> String {
    row(report, id)["assurance"]["standing"]
        .as_str()
        .unwrap_or_else(|| panic!("no standing for {id} in {report}"))
        .to_string()
}

fn ids(report: &serde_json::Value) -> Vec<String> {
    report["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["change_id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn every_integrated_change_lists_the_reads_it_received() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    let read = integrate(&repo, &change("read", &[OPUS_READ]));
    let bare = integrate(&repo, &change("bare", &[]));
    stdout(repo.arc(&repo.root).args(["begin", "open-change"]));

    let report = assurance(&fake, &repo, &[]);
    assert_eq!(report["schema"], "arc-assurance/1", "{report}");
    assert_eq!(report["stale"], false, "{report}");
    assert_eq!(ids(&report).len(), 2, "{report}");
    let reads = row(&report, &read)["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 1, "{report}");
    assert_eq!(reads[0]["kind"], "verdict", "{report}");
    assert_eq!(reads[0]["verdict"], "approved", "{report}");
    assert_eq!(reads[0]["model"], OPUS_READ, "{report}");
    assert_eq!(reads[0]["effort"], "xhigh", "{report}");
    assert!(reads[0]["at"].is_string(), "{report}");
    assert_eq!(
        row(&report, &bare)["reads"],
        serde_json::json!([]),
        "{report}"
    );
    assert_eq!(row(&report, &bare)["debt"], "owed", "{report}");
    // The view asks routing for nothing unless the standing is requested.
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(row(&report, &read).get("assurance").is_none(), "{report}");
}

#[test]
fn an_audit_is_a_read_beside_the_verdicts() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    let id = integrate(&repo, &change("audited", &[]));
    stdout(repo.arc(&repo.root).env("ARC_ACTOR", "auditor").args([
        "--model",
        ASTRA_READ,
        "audit",
        "audited",
        "--verdict",
        "approved",
    ]));
    let report = assurance(&fake, &repo, &[]);
    let reads = row(&report, &id)["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 1, "{report}");
    assert_eq!(reads[0]["kind"], "audit", "{report}");
    assert_eq!(reads[0]["model"], ASTRA_READ, "{report}");
}

#[test]
fn a_change_approved_by_an_eligible_read_at_the_frontier_is_not_stale() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at");
    let id = integrate(&repo, &change("fresh", &[ASTRA_READ]));

    let report = assurance(&fake, &repo, &["--stale"]);
    assert!(
        ids(&report).is_empty(),
        "a fresh change is not listed: {report}"
    );
    assert_eq!(report["stale"], true, "{report}");
    let _ = id;
}

#[test]
fn a_same_family_read_at_the_frontier_tier_leaves_the_change_owed() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(OPUS_READ, false, 3, "at");
    let id = integrate(&repo, &change("family", &[OPUS_READ]));

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "owed", "{report}");
}

#[test]
fn an_unestablished_author_floor_is_unknown_with_no_eligible_read() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author_with_status("claude-sonnet-5-5#high", "floor-unknown", None)
        .read(OPUS_READ, false, 3, "unranked");
    let id = integrate(&repo, &change("unknown-floor", &[OPUS_READ]));

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "unknown", "{report}");
    assert_eq!(
        row(&report, &id)["assurance"]["reason"],
        "floor-unknown",
        "{report}"
    );
}

#[test]
fn a_malformed_routing_answer_keeps_its_fixed_reason() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(OPUS_READ, true, 3, "not-a-standing");
    let id = integrate(&repo, &change("malformed-routing", &[OPUS_READ]));

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "unknown", "{report}");
    assert_eq!(
        row(&report, &id)["assurance"]["reason"],
        "routing-malformed",
        "{report}"
    );
}

#[test]
fn an_oversized_routing_answer_is_unknown() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(OPUS_READ, true, 2, "below");
    let author = fake.dir.join("author-claude-sonnet-5-5_high.json");
    let header = fs::read_to_string(&author).unwrap();
    fs::write(&author, format!("{}{header}", " ".repeat(1024 * 1024))).unwrap();
    let id = integrate(&repo, &change("oversized-routing", &[OPUS_READ]));

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "unknown", "{report}");
    assert_eq!(
        row(&report, &id)["assurance"]["reason"],
        "routing-malformed",
        "{report}"
    );
}

#[test]
fn a_change_whose_only_read_is_below_the_frontier_is_stale_with_its_gap() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    let id = integrate(&repo, &change("below", &["gpt-5-5#high"]));

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "stale", "{report}");
    let judged = &row(&report, &id)["assurance"];
    assert_eq!(judged["components"]["frontier_gap"], 2, "{report}");
    assert_eq!(judged["route_version"], "r1", "{report}");
    assert_eq!(
        judged["authors"],
        serde_json::json!(["claude-sonnet-5-5#high"]),
        "{report}"
    );
    assert_eq!(
        judged["components"]["live_fraction"]["fraction"], 1.0,
        "{report}"
    );
    assert_eq!(
        judged["components"]["live_fraction"]["added"], 3,
        "{report}"
    );
    assert!(judged["components"]["age_seconds"].is_number(), "{report}");

    let text = stdout(
        fake.arc(&repo, &repo.root)
            .args(["query", "--assurance", "--stale"]),
    );
    assert!(text.contains("standing: stale"), "{text}");
    assert!(text.contains("frontier gap: 2"), "{text}");
}

#[test]
fn a_change_whose_lines_were_all_rewritten_has_nothing_to_refresh() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    let id = integrate(&repo, &change("rewritten", &["gpt-5-5#high"]));
    repo.commit(
        &repo.root,
        "rewritten.txt",
        "wholly\nnew\ncontent\n",
        "rewrite it",
    );

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "no-live-lines", "{report}");
    let live = &row(&report, &id)["assurance"]["components"]["live_fraction"];
    assert_eq!(live["fraction"], 0.0, "{report}");
    assert_eq!(live["live"], 0, "{report}");
}

#[test]
fn a_file_moved_later_keeps_its_lines_live() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    let id = integrate(&repo, &change("moved", &["gpt-5-5#high"]));
    git(&repo.root, &["mv", "moved.txt", "relocated.txt"]);
    git(&repo.root, &["commit", "-m", "move it"]);

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "stale", "{report}");
    let live = &row(&report, &id)["assurance"]["components"]["live_fraction"];
    assert_eq!(live["live"], 3, "{report}");
}

#[test]
fn a_danger_path_change_sorts_before_a_plain_change_with_the_same_gap() {
    let repo = repo_with_danger();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    // The plain change is older and has the lower change id, so only the
    // exposure component can put the dangerous one first.
    let plain = integrate(&repo, &change("a-plain", &["gpt-5-5#high"]));
    let mut dangerous = change("z-danger", &["gpt-5-5#high"]);
    dangerous.file = ("danger/engine.txt", "one\ntwo\nthree\n");
    let danger = integrate(&repo, &dangerous);

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(
        ids(&report),
        vec![danger.clone(), plain.clone()],
        "{report}"
    );
    let exposure = &row(&report, &danger)["assurance"]["components"]["exposure"];
    assert_eq!(exposure["state"], "touched", "{report}");
    assert_eq!(exposure["paths"], 1, "{report}");
    let exposure = &row(&report, &plain)["assurance"]["components"]["exposure"];
    assert_eq!(exposure["state"], "untouched", "{report}");
}

#[test]
fn routing_unavailable_leaves_every_row_unknown_and_listed() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    let one = integrate(&repo, &change("one", &[OPUS_READ]));
    let two = integrate(&repo, &change("two", &[ASTRA_READ]));
    // No `agent-routing` is on this PATH at all.
    let empty = repo.home.join("empty-bin");
    fs::create_dir_all(&empty).unwrap();
    let report = json_stdout(
        repo.arc(&repo.root)
            .env("PATH", format!("{}:/usr/bin:/bin", empty.display()))
            .args(["query", "--assurance", "--stale", "--json"]),
    );
    for id in [&one, &two] {
        assert_eq!(standing(&report, id), "unknown", "{report}");
        assert_eq!(
            row(&report, id)["assurance"]["reason"],
            "routing-unavailable",
            "{report}"
        );
        // The other components do not depend on routing.
        assert_eq!(
            row(&report, id)["assurance"]["components"]["live_fraction"]["fraction"],
            1.0,
            "{report}"
        );
    }

    // A routing that runs and fails is the same unavailability, and says
    // nothing of what it printed.
    fs::write(fake.dir.join("fail"), "").unwrap();
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &one), "unknown", "{report}");
    assert!(!report.to_string().contains("fake-routing"), "{report}");
}

#[test]
fn a_change_with_two_implementing_models_is_stale_when_either_frontier_is_above() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    // The read meets the first author's frontier and falls short of the
    // second's.
    fake.author("claude-sonnet-5-5#high", 1)
        .author("gpt-6-sol#medium", FRONTIER_TIER)
        .read_for("claude-sonnet-5-5#high", "gpt-5-5#high", true, 1, "at")
        .read_for("gpt-6-sol#medium", "gpt-5-5#high", true, 1, "below");
    let mut both = change("both", &["gpt-5-5#high"]);
    both.authors = &[SONNET_AUTHOR, SOL_AUTHOR];
    let id = integrate(&repo, &both);

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "stale", "{report}");
    assert_eq!(
        row(&report, &id)["assurance"]["authors"],
        serde_json::json!(["claude-sonnet-5-5#high", "gpt-6-sol#medium"]),
        "{report}"
    );
    assert_eq!(fake.calls().len(), 2, "{:?}", fake.calls());
}

#[test]
fn routing_is_asked_once_per_distinct_author_and_reads() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    for slug in ["one", "two", "three"] {
        integrate(&repo, &change(slug, &["gpt-5-5#high"]));
    }
    assurance(&fake, &repo, &["--stale"]);
    assert_eq!(
        fake.calls(),
        vec!["claude-sonnet-5-5#high gpt-5-5#high".to_string()]
    );
}

#[test]
fn a_read_without_a_recorded_model_is_unknown_never_fresh() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER);
    let id = integrate(&repo, &change("unrecorded", &[""]));
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "unknown", "{report}");
    assert_eq!(
        row(&report, &id)["assurance"]["reason"],
        "read-model-unrecorded",
        "{report}"
    );
}

#[test]
fn a_read_routing_refuses_does_not_hide_the_others() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    let known = integrate(&repo, &change("known", &["gpt-5-5#high"]));
    // A change with a stale read and one routing has never heard of cannot be
    // called stale: the unheard-of read may stand at the frontier.
    let mixed = integrate(&repo, &change("mixed", &["gpt-5-5#high", "mystery#high"]));
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &known), "stale", "{report}");
    assert_eq!(standing(&report, &mixed), "unknown", "{report}");
    assert_eq!(
        row(&report, &mixed)["assurance"]["reason"],
        "read-unassessed",
        "{report}"
    );
}

#[test]
fn an_author_routing_does_not_know_leaves_the_change_unknown() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.read("gpt-5-5#high", true, 1, "below");
    let id = integrate(&repo, &change("stranger", &["gpt-5-5#high"]));
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "unknown", "{report}");
    assert_eq!(
        row(&report, &id)["assurance"]["reason"],
        "routing-refused",
        "{report}"
    );
}

fn cache_dir(repo: &Repo) -> PathBuf {
    repo.root.join(".git/arc/cache/assurance")
}

fn cache_files(repo: &Repo) -> Vec<String> {
    let mut names = fs::read_dir(cache_dir(repo))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Say something else of a change's cached live lines, so a read that
/// reports it came from the cache and one that reports 3 measured again.
fn plant_live(repo: &Repo, id: &str, live: u64) -> serde_json::Value {
    let file = cache_dir(repo).join(format!("{id}.json"));
    let mut entry: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    entry["live"] = serde_json::json!(live);
    fs::write(&file, entry.to_string()).unwrap();
    entry
}

fn live_of(report: &serde_json::Value, id: &str) -> serde_json::Value {
    row(report, id)["assurance"]["components"]["live_fraction"]["live"].clone()
}

/// A change integrated and read once, with its cache written.
fn cached_change(slug: &str) -> (Repo, FakeRouting, String) {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    let id = integrate(&repo, &change(slug, &["gpt-5-5#high"]));
    let first = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&first, &id), 3, "{first}");
    (repo, fake, id)
}

#[test]
fn the_blame_is_kept_once_per_change() {
    let (repo, fake, id) = cached_change("cached");
    assert_eq!(cache_files(&repo), vec![format!("{id}.json")]);

    // A second read answers from the cache: an entry that says something else
    // is what it reports.
    plant_live(&repo, &id, 1);
    let second = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&second, &id), 1, "{second}");
}

#[test]
fn an_unrelated_commit_leaves_the_cached_blame_in_force() {
    let (repo, fake, id) = cached_change("unrelated");
    plant_live(&repo, &id, 1);
    repo.commit(&repo.root, "elsewhere.txt", "x\n", "unrelated");
    let head = repo.head(&repo.root);

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&report, &id), 1, "{report}");
    // The entry follows HEAD, so the next read diffs a shorter range, and
    // the ledger holds one file for the change however many HEADs it saw.
    let file = cache_dir(&repo).join(format!("{id}.json"));
    let entry: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(entry["head"], head.as_str());
    assert_eq!(cache_files(&repo), vec![format!("{id}.json")]);
}

#[test]
fn a_commit_touching_the_changes_file_measures_it_again() {
    let (repo, fake, id) = cached_change("touched");
    plant_live(&repo, &id, 1);
    repo.commit(
        &repo.root,
        "touched.txt",
        "one\ntwo\nthree\nfour\n",
        "extend",
    );
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&report, &id), 3, "{report}");

    // A move of the file counts as touching it.
    plant_live(&repo, &id, 1);
    git(&repo.root, &["mv", "touched.txt", "relocated.txt"]);
    git(&repo.root, &["commit", "-m", "move it"]);
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&report, &id), 3, "{report}");
    assert_eq!(cache_files(&repo), vec![format!("{id}.json")]);
}

#[test]
fn a_rewound_head_measures_the_change_again() {
    let (repo, fake, id) = cached_change("rewound");
    repo.commit(&repo.root, "elsewhere.txt", "x\n", "unrelated");
    assurance(&fake, &repo, &["--stale"]);
    plant_live(&repo, &id, 1);
    // The cached head is no longer behind HEAD.
    git(&repo.root, &["reset", "--hard", "HEAD~1"]);
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&report, &id), 3, "{report}");
}

#[test]
fn a_cache_file_named_by_head_is_ignored_and_removed() {
    let (repo, fake, id) = cached_change("legacy");
    let head = repo.head(&repo.root);
    let old = cache_dir(&repo).join(format!("{head}-{id}.json"));
    fs::write(
        &old,
        format!(
            "{{\"format\":1,\"head\":\"{head}\",\"change_id\":\"{id}\",\"added\":3,\"live\":1}}"
        ),
    )
    .unwrap();
    // Another change's file of the same shape is left alone.
    let other = cache_dir(&repo).join(format!("{head}-other-change.json"));
    fs::write(&other, "{}").unwrap();
    fs::remove_file(cache_dir(&repo).join(format!("{id}.json"))).unwrap();

    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(live_of(&report, &id), 3, "{report}");
    assert!(!old.exists());
    assert!(other.exists());
    assert!(cache_dir(&repo).join(format!("{id}.json")).exists());
}

#[test]
fn a_change_whose_blame_fails_keeps_its_other_components() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    let id = integrate(&repo, &change("blamed", &["gpt-5-5#high"]));
    // The reviewed range is gone from this checkout's view of history.
    let onto = repo.home.join("elsewhere");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "--detach",
            onto.to_str().unwrap(),
            "HEAD~1",
        ],
    );

    let report =
        json_stdout(
            fake.arc(&repo, &onto)
                .args(["query", "--assurance", "--stale", "--json"]),
        );
    assert_eq!(standing(&report, &id), "stale", "{report}");
    let components = &row(&report, &id)["assurance"]["components"];
    assert_eq!(
        components["live_fraction"]["reason"], "not-reachable-from-head",
        "{report}"
    );
    assert!(
        components["live_fraction"].get("fraction").is_none(),
        "{report}"
    );
    assert_eq!(components["frontier_gap"], 2, "{report}");
}

#[test]
fn no_path_or_raw_text_travels_in_the_view() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    integrate(&repo, &change("private", &[OPUS_READ]));
    let report = assurance(&fake, &repo, &["--stale"]).to_string();
    let home = repo.home.to_string_lossy().to_string();
    assert!(!report.contains(&home), "{report}");
}

#[test]
fn assurance_never_gates_an_integration() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read("gpt-5-5#high", true, 1, "below");
    integrate(&repo, &change("stale-one", &["gpt-5-5#high"]));
    assurance(&fake, &repo, &["--stale"]);
    // A stale change in the ledger does not stand in the way of the next.
    integrate(&repo, &change("next", &["gpt-5-5#high"]));
}

/// Claim: under `review_clearance = "assessed"` assurance counts only a read
/// that clears, so an approving audit with no assessment is listed as a
/// findings read and leaves the change owed. Rejects such an audit, which
/// counts without the policy, refreshing assurance as if it had cleared.
#[test]
fn under_the_clearance_policy_a_non_clearing_audit_does_not_count() {
    let audited = |policy: Option<&str>| {
        let repo = Repo::new();
        if let Some(policy) = policy {
            fs::create_dir_all(repo.root.join(".arc")).unwrap();
            fs::write(repo.root.join(".arc/policy.toml"), policy).unwrap();
            git(&repo.root, &["add", ".arc/policy.toml"]);
            git(&repo.root, &["commit", "-m", "policy"]);
        }
        let fake = FakeRouting::new(&repo);
        fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
            .read(ASTRA_READ, true, 3, "at");
        let id = integrate(&repo, &change("audited", &[]));
        stdout(repo.arc(&repo.root).env("ARC_ACTOR", "auditor").args([
            "--model",
            ASTRA_READ,
            "audit",
            "audited",
            "--verdict",
            "approved",
        ]));
        let report = assurance(&fake, &repo, &["--stale"]);
        (id, report)
    };

    let (_, legacy) = audited(None);
    assert!(ids(&legacy).is_empty(), "counted and fresh: {legacy}");

    let (id, assessed) = audited(Some("[policy]\nreview_clearance = \"assessed\"\n"));
    assert_eq!(standing(&assessed, &id), "owed", "{assessed}");
    let read = &row(&assessed, &id)["reads"][0];
    assert_eq!(read["counts"], false, "{assessed}");
    assert_eq!(read["read_kind"], "findings", "{assessed}");
    assert_eq!(read["findings_reason"], "no-assessment", "{assessed}");
}

/// Claim: under `review_clearance = "assessed"` a clearing, bound audit of
/// one file does not refresh whole-change assurance, and a whole clearing
/// audit of the same subject does. Rejects a scoped read refreshing the
/// whole change because its reader qualifies to clear.
#[test]
fn under_the_clearance_policy_only_a_whole_clearing_audit_refreshes_assurance() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nreview_clearance = \"assessed\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at");
    let id = integrate(&repo, &change("scoped", &[]));
    let assessment = repo.home.join("clears.json");
    fs::write(
        &assessment,
        serde_json::json!({
            "schema": "agent-routing-assessment/2",
            "independence": "eligible",
            "findings": "eligible",
            "clears": true,
            "qualifiers": [],
            "route_version": "2026.11.3",
            "reviewer": {"identities": ["gpt-6-astra"], "effort": "xhigh"},
            "authors": [{"identities": ["claude-sonnet-5-5"], "effort": "high"}],
        })
        .to_string(),
    )
    .unwrap();
    let audit = |extent: &[&str]| {
        stdout(
            repo.arc(&repo.root)
                .env("ARC_ACTOR", "auditor")
                .args(["--model", ASTRA_READ, "audit", "scoped"])
                .args(["--verdict", "approved", "--assessment"])
                .arg(&assessment)
                .args(extent),
        )
    };

    audit(&["--extent-paths", "scoped.txt"]);
    let report = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(standing(&report, &id), "owed", "{report}");
    let read = &row(&report, &id)["reads"][0];
    assert_eq!(read["read_kind"], "clearing", "{report}");
    assert_eq!(read["coverage"], "partial", "{report}");
    assert_eq!(read["counts"], false, "{report}");

    audit(&["--extent", "whole"]);
    let report = assurance(&fake, &repo, &["--stale"]);
    assert!(
        ids(&report).is_empty(),
        "a whole clearing read refreshes: {report}"
    );
    let report = assurance(&fake, &repo, &[]);
    let reads = row(&report, &id)["reads"].as_array().unwrap();
    assert_eq!(reads[1]["coverage"], "whole", "{report}");
    assert_eq!(reads[1]["counts"], true, "{report}");
}

fn claude_recording(repo: &Repo, session: &str, model: &str, effort: &str) -> PathBuf {
    let project = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{session}.jsonl"));
    let rows = [
        serde_json::json!({
            "type": "user",
            "promptSource": "typed",
            "uuid": "u1",
            "timestamp": "2026-01-01T10:00:00Z",
            "message": {"role": "user", "content": "review prompt"}
        }),
        serde_json::json!({
            "type": "assistant",
            "uuid": "a1",
            "timestamp": "2026-01-01T10:00:01Z",
            "perTurnEffort": effort,
            "message": {"role": "assistant", "model": model, "content": "review answer"}
        }),
    ];
    fs::write(&path, rows.map(|row| row.to_string() + "\n").concat()).unwrap();
    path
}

fn codex_recording_with_effort(repo: &Repo, session: &str, model: &str, effort: &str) -> PathBuf {
    let day = repo.home.join("codex-state/sessions/2026/07/24");
    fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-07-24T00-00-00-{session}.jsonl"));
    let rows = [
        serde_json::json!({"type":"session_meta","timestamp":"2026-07-24T00:00:00Z","payload":{"id":session}}),
        serde_json::json!({"type":"turn_context","timestamp":"2026-07-24T00:00:01Z","payload":{"model":model,"effort":effort}}),
        serde_json::json!({"type":"response_item","timestamp":"2026-07-24T00:00:02Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"review"}]}}),
        serde_json::json!({"type":"response_item","timestamp":"2026-07-24T00:00:03Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"approved"}]}}),
    ];
    fs::write(&path, rows.map(|row| row.to_string() + "\n").concat()).unwrap();
    path
}

fn snapshot_change(repo: &Repo, slug: &str) -> String {
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    let path = worktree.join(format!("{slug}.txt"));
    fs::write(&path, "one\ntwo\nthree\n").unwrap();
    git(&worktree, &["add", "."]);
    git(
        &worktree,
        &[
            "commit",
            "-m",
            &format!("feat: {slug}\n\nImplemented-by: {SONNET_AUTHOR}"),
        ],
    );
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    id
}

fn claude_reviewer(repo: &Repo, actor: &str, session: &str) -> AssertCommand {
    let mut cmd = repo.arc(&repo.root);
    cmd.env("ARC_ACTOR", actor)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", session)
        .env("CLAUDE_SESSION_ID", session)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"));
    cmd
}

/// Claim: a counting read whose declared model disagrees with the coordinate
/// its session store observed is marked `model-contested`, preserves both
/// coordinates in JSON and text, is excluded from routing and established
/// strength regardless of which coordinate ranks higher, and leaves verdict
/// eligibility, clearance and debt untouched. Rejects placing a contested read
/// at its declared model (claiming fresh for a lower observation) or at its
/// observed model (claiming fresh for a higher observation).
#[test]
fn contested_reads_are_unassessed_in_both_directions_and_preserve_both_coordinates() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at")
        .read("gpt-5-5#high", true, 1, "below")
        .read("gpt-6-astra#low", true, 1, "below");

    // 1. High declaration + lower observation (verdict).
    let high_decl_session = "11111111-2222-3333-4444-555555555501";
    claude_recording(&repo, high_decl_session, "gpt-5-5", "high");
    let high_decl = snapshot_change(&repo, "high-decl");
    stdout(
        claude_reviewer(&repo, "reviewer-high", high_decl_session).args([
            "--model",
            ASTRA_READ,
            "review",
            "high-decl",
            "--verdict",
            "approved",
        ]),
    );
    // Negative control: verdict eligibility and integration are unaffected by
    // assurance's contested-model view.
    stdout(repo.arc(&repo.root).args(["integrate", "high-decl"]));

    // 2. Lower declaration + higher observation (verdict).
    let low_decl_session = "11111111-2222-3333-4444-555555555502";
    claude_recording(&repo, low_decl_session, "gpt-6-astra", "xhigh");
    let low_decl = snapshot_change(&repo, "low-decl");
    stdout(
        claude_reviewer(&repo, "reviewer-low", low_decl_session).args([
            "--model",
            "gpt-5-5#high",
            "review",
            "low-decl",
            "--verdict",
            "approved",
        ]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", "low-decl"]));

    // 3. Lower declaration + higher observation (audit).
    let audit_session = "11111111-2222-3333-4444-555555555503";
    claude_recording(&repo, audit_session, "gpt-6-astra", "xhigh");
    let audited = integrate(&repo, &change("contested-audit", &[]));
    stdout(claude_reviewer(&repo, "auditor-low", audit_session).args([
        "--model",
        "gpt-5-5#high",
        "audit",
        "contested-audit",
        "--verdict",
        "approved",
    ]));

    // 4. Same model, differing effort (verdict).
    let effort_session = "11111111-2222-3333-4444-555555555504";
    claude_recording(&repo, effort_session, "gpt-6-astra", "low");
    let effort_diff = snapshot_change(&repo, "effort-diff");
    stdout(
        claude_reviewer(&repo, "reviewer-effort", effort_session).args([
            "--model",
            ASTRA_READ,
            "review",
            "effort-diff",
            "--verdict",
            "approved",
        ]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", "effort-diff"]));

    // Non-stale assurance view preserves both coordinates and `model-contested`.
    let plain = assurance(&fake, &repo, &[]);
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    for (id, kind, declared, declared_effort, observed, observed_effort, expected_debt) in [
        (
            &high_decl,
            "verdict",
            ASTRA_READ,
            "xhigh",
            "gpt-5-5#high",
            "high",
            None,
        ),
        (
            &low_decl,
            "verdict",
            "gpt-5-5#high",
            "high",
            ASTRA_READ,
            "xhigh",
            None,
        ),
        (
            &audited,
            "audit",
            "gpt-5-5#high",
            "high",
            ASTRA_READ,
            "xhigh",
            Some("discharged"),
        ),
        (
            &effort_diff,
            "verdict",
            ASTRA_READ,
            "xhigh",
            "gpt-6-astra#low",
            "low",
            None,
        ),
    ] {
        let entry = row(&plain, id);
        assert_eq!(
            entry.get("debt").and_then(|v| v.as_str()),
            expected_debt,
            "{entry}"
        );
        let read = &entry["reads"][0];
        assert_eq!(read["kind"], kind, "{entry}");
        assert_eq!(read["counts"], true, "{entry}");
        assert_eq!(read["model"], declared, "{entry}");
        assert_eq!(read["effort"], declared_effort, "{entry}");
        assert_eq!(read["observed_model"], observed, "{entry}");
        assert_eq!(read["observed_effort"], observed_effort, "{entry}");
        assert_eq!(read["unassessed_reason"], "model-contested", "{entry}");
    }

    // Stale assurance view marks every contested change unknown with
    // `model-contested`, leaves `frontier_gap` absent, and never asks routing
    // to place any contested coordinate.
    let stale = assurance(&fake, &repo, &["--stale"]);
    assert!(
        fake.calls().is_empty(),
        "contested reads must not be sent to routing: {:?}",
        fake.calls()
    );
    assert_eq!(ids(&stale).len(), 4, "{stale}");
    for id in [&high_decl, &low_decl, &audited, &effort_diff] {
        assert_eq!(standing(&stale, id), "unknown", "{stale}");
        let judged = &row(&stale, id)["assurance"];
        assert_eq!(judged["reason"], "model-contested", "{stale}");
        assert!(
            judged["components"].get("frontier_gap").is_none(),
            "contested read must not claim a tier gap: {stale}"
        );
    }

    // Text views show both coordinates and `model-contested`.
    let text_plain = stdout(fake.arc(&repo, &repo.root).args(["query", "--assurance"]));
    assert!(
        text_plain.contains("gpt-6-astra#xhigh (observed: gpt-5-5#high; model-contested)"),
        "{text_plain}"
    );
    assert!(
        text_plain.contains("gpt-5-5#high (observed: gpt-6-astra#xhigh; model-contested)"),
        "{text_plain}"
    );
    assert!(
        text_plain.contains("gpt-6-astra#xhigh (observed: gpt-6-astra#low; model-contested)"),
        "{text_plain}"
    );
    let text_stale = stdout(
        fake.arc(&repo, &repo.root)
            .args(["query", "--assurance", "--stale"]),
    );
    assert!(
        text_stale.contains("standing: unknown (model-contested)"),
        "{text_stale}"
    );
    assert!(text_stale.contains("frontier gap: unknown"), "{text_stale}");
}

/// Claim: identical declared and observed coordinates receive normal assessed
/// placement, and ordinary missing effort remains `read-effort-unrecorded` with
/// no contested-model markers.
#[test]
fn identical_coordinates_and_ordinary_missing_effort_stay_unchanged() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at");

    let agree_session = "11111111-2222-3333-4444-555555555510";
    claude_recording(&repo, agree_session, "gpt-6-astra", "xhigh");
    let agreed = snapshot_change(&repo, "agreed");
    stdout(
        claude_reviewer(&repo, "reviewer-agree", agree_session).args([
            "--model",
            ASTRA_READ,
            "review",
            "agreed",
            "--verdict",
            "approved",
        ]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", "agreed"]));

    let missing_effort = integrate(&repo, &change("no-effort", &["gpt-5-5"]));

    let plain = assurance(&fake, &repo, &[]);
    let agreed_read = &row(&plain, &agreed)["reads"][0];
    assert_eq!(agreed_read["model"], ASTRA_READ, "{plain}");
    assert!(agreed_read.get("observed_model").is_none(), "{plain}");
    assert!(agreed_read.get("observed_effort").is_none(), "{plain}");
    assert!(agreed_read.get("unassessed_reason").is_none(), "{plain}");

    let missing_read = &row(&plain, &missing_effort)["reads"][0];
    assert_eq!(missing_read["model"], "gpt-5-5", "{plain}");
    assert!(missing_read.get("effort").is_none(), "{plain}");
    assert!(missing_read.get("observed_model").is_none(), "{plain}");
    assert!(missing_read.get("unassessed_reason").is_none(), "{plain}");

    let stale = assurance(&fake, &repo, &["--stale"]);
    // `agreed` is fresh (not listed); `missing_effort` is unknown with
    // `read-effort-unrecorded`.
    assert_eq!(ids(&stale), vec![missing_effort.clone()], "{stale}");
    assert_eq!(standing(&stale, &missing_effort), "unknown", "{stale}");
    assert_eq!(
        row(&stale, &missing_effort)["assurance"]["reason"],
        "read-effort-unrecorded",
        "{stale}"
    );
    assert_eq!(
        fake.calls(),
        vec![format!("claude-sonnet-5-5#high {ASTRA_READ}")]
    );
}

/// Claim: on delegated `--on-behalf-of` reads, a recorder model differing from
/// the represented subject never contests the subject's read; only a
/// disagreement in the subject's own session store contests it, carrying the
/// subject's observed model rather than the recorder's.
#[test]
fn delegated_subject_disagreement_stays_separate_from_recorder_model() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at");

    let recorder_session = "22222222-3333-4444-5555-666666666600";
    claude_recording(&repo, recorder_session, "recorder-model", "low");
    let codex_home = repo.home.join("codex-state");

    // 1. Sessionless subject: recorder observed a different model, subject is uncontested.
    let sessionless = snapshot_change(&repo, "delegated-sessionless");
    stdout(
        claude_reviewer(&repo, "lead-recorder", recorder_session)
            .env("CODEX_HOME", &codex_home)
            .args([
                "review",
                "delegated-sessionless",
                "--verdict",
                "approved",
                "--on-behalf-of",
                &format!("codex:{ASTRA_READ}"),
            ]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", "delegated-sessionless"]),
    );

    // 2. Session-bearing subject whose own store agrees with declaration,
    //    while recorder has a completely different model -> uncontested.
    let subject_agree_session = "01a12b77-6c25-7c01-b325-6e5e44523c01";
    codex_recording_with_effort(&repo, subject_agree_session, "gpt-6-astra", "xhigh");
    let subject_agree = snapshot_change(&repo, "delegated-agree");
    stdout(
        claude_reviewer(&repo, "lead-recorder", recorder_session)
            .env("CODEX_HOME", &codex_home)
            .args([
                "review",
                "delegated-agree",
                "--verdict",
                "approved",
                "--on-behalf-of",
                &format!("codex:{subject_agree_session}:{ASTRA_READ}"),
            ]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", "delegated-agree"]));

    // 3. Session-bearing subject whose own store observed a lower model,
    //    while recorder observed a third model -> contested with subject's
    //    observed model (never the recorder's).
    let subject_disagree_session = "01a12b77-6c25-7c01-b325-6e5e44523c02";
    codex_recording_with_effort(&repo, subject_disagree_session, "gpt-5-5", "high");
    let subject_disagree = snapshot_change(&repo, "delegated-disagree");
    stdout(
        claude_reviewer(&repo, "lead-recorder", recorder_session)
            .env("CODEX_HOME", &codex_home)
            .args([
                "review",
                "delegated-disagree",
                "--verdict",
                "approved",
                "--on-behalf-of",
                &format!("codex:{subject_disagree_session}:{ASTRA_READ}"),
            ]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", "delegated-disagree"]),
    );

    let plain = assurance(&fake, &repo, &[]);
    for id in [&sessionless, &subject_agree] {
        let read = &row(&plain, id)["reads"][0];
        assert_eq!(read["model"], ASTRA_READ, "{plain}");
        assert!(read.get("observed_model").is_none(), "{plain}");
        assert!(read.get("unassessed_reason").is_none(), "{plain}");
    }

    let stale = assurance(&fake, &repo, &["--stale"]);
    // Only the genuinely contested subject appears in `--stale`; the two
    // uncontested delegated reads are fresh.
    assert_eq!(ids(&stale), vec![subject_disagree.clone()], "{stale}");
    assert_eq!(standing(&stale, &subject_disagree), "unknown", "{stale}");
    assert_eq!(
        row(&stale, &subject_disagree)["assurance"]["reason"],
        "model-contested",
        "{stale}"
    );
    let read = &row(&stale, &subject_disagree)["reads"][0];
    assert_eq!(read["model"], ASTRA_READ, "{stale}");
    assert_eq!(read["observed_model"], "gpt-5-5#high", "{stale}");
    assert_eq!(read["unassessed_reason"], "model-contested", "{stale}");
    assert!(
        !stale.to_string().contains("recorder-model"),
        "recorder model must not leak into subject disagreement: {stale}"
    );
}

/// Claim: contested reads group under `unknown` in `--stale` ordering (after
/// `stale` and before `owed`), are excluded from routing queries even beside
/// another clean read, yield to a subsequent clean frontier read while
/// preserving the contested read's coordinates, and never alter assessed
/// review-debt clearance.
#[test]
fn contested_grouping_counts_refresh_and_clearance_negative_control() {
    let repo = Repo::new();
    let fake = FakeRouting::new(&repo);
    fake.author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at")
        .read("gpt-5-5#high", true, 1, "below");

    let stale_id = integrate(&repo, &change("a-stale", &["gpt-5-5#high"]));
    let owed_id = integrate(&repo, &change("b-owed", &[]));
    let fresh_id = integrate(&repo, &change("c-fresh", &[ASTRA_READ]));

    // Contested verdict + clean below-frontier audit on one change: routing
    // must be asked only for the clean audit's coordinate, and standing stays
    // `unknown (model-contested)` with no `frontier_gap`.
    let session = "11111111-2222-3333-4444-555555555520";
    claude_recording(&repo, session, "gpt-5-5", "high");
    let mixed_id = snapshot_change(&repo, "d-mixed");
    stdout(claude_reviewer(&repo, "reviewer-mixed", session).args([
        "--model",
        ASTRA_READ,
        "review",
        "d-mixed",
        "--verdict",
        "approved",
    ]));
    stdout(repo.arc(&repo.root).args(["integrate", "d-mixed"]));
    stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "auditor-below")
            .args([
                "--model",
                "gpt-5-5#high",
                "audit",
                "d-mixed",
                "--verdict",
                "approved",
            ]),
    );

    let report = assurance(&fake, &repo, &["--stale"]);
    // Grouping and queue rank: stale (0), unknown/model-contested (1), owed (2);
    // fresh (4) is excluded.
    assert_eq!(
        ids(&report),
        vec![stale_id.clone(), mixed_id.clone(), owed_id.clone()],
        "{report}"
    );
    assert_eq!(standing(&report, &stale_id), "stale", "{report}");
    assert_eq!(standing(&report, &mixed_id), "unknown", "{report}");
    assert_eq!(
        row(&report, &mixed_id)["assurance"]["reason"],
        "model-contested",
        "{report}"
    );
    assert!(
        row(&report, &mixed_id)["assurance"]["components"]
            .get("frontier_gap")
            .is_none(),
        "{report}"
    );
    assert_eq!(standing(&report, &owed_id), "owed", "{report}");
    assert_eq!(
        row(&report, &mixed_id)["reads"].as_array().unwrap().len(),
        2
    );
    // Routing was called once for `gpt-5-5#high` (shared by `a-stale` and
    // `d-mixed`'s clean audit) and once for `ASTRA_READ` (`c-fresh`); never
    // with `d-mixed`'s contested coordinate combined with `gpt-5-5#high`.
    assert_eq!(
        fake.calls(),
        vec![
            "claude-sonnet-5-5#high gpt-5-5#high".to_string(),
            format!("claude-sonnet-5-5#high {ASTRA_READ}"),
        ]
    );
    let _ = fresh_id;

    // Adding a clean uncontested frontier audit refreshes `d-mixed` to fresh
    // while keeping the earlier contested read intact in `query --assurance`.
    stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "auditor-fresh")
            .args([
                "--model",
                ASTRA_READ,
                "audit",
                "d-mixed",
                "--verdict",
                "approved",
            ]),
    );
    let after = assurance(&fake, &repo, &["--stale"]);
    assert_eq!(ids(&after), vec![stale_id, owed_id], "{after}");
    let plain_after = assurance(&fake, &repo, &[]);
    let reads = row(&plain_after, &mixed_id)["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 3, "{plain_after}");
    assert_eq!(
        reads[0]["unassessed_reason"], "model-contested",
        "{plain_after}"
    );
    assert_eq!(reads[0]["observed_model"], "gpt-5-5#high", "{plain_after}");
    assert!(reads[2].get("unassessed_reason").is_none(), "{plain_after}");

    // Negative control under `review_clearance = "assessed"`: a bound clearing
    // audit carrying a model disagreement still discharges review debt, while
    // assurance refuses to treat it as established strength.
    let assessed_repo = Repo::new();
    fs::create_dir_all(assessed_repo.root.join(".arc")).unwrap();
    fs::write(
        assessed_repo.root.join(".arc/policy.toml"),
        "[policy]\nreview_clearance = \"assessed\"\n",
    )
    .unwrap();
    git(&assessed_repo.root, &["add", ".arc/policy.toml"]);
    git(&assessed_repo.root, &["commit", "-m", "policy"]);
    let assessed_fake = FakeRouting::new(&assessed_repo);
    assessed_fake
        .author("claude-sonnet-5-5#high", FRONTIER_TIER)
        .read(ASTRA_READ, true, 3, "at")
        .read("gpt-5-5#high", true, 1, "below");
    let debt_id = integrate(&assessed_repo, &change("assessed-contested", &[]));
    let audit_session = "11111111-2222-3333-4444-555555555530";
    claude_recording(&assessed_repo, audit_session, "gpt-5-5", "high");
    let assessment = assessed_repo.home.join("clears-observed.json");
    fs::write(
        &assessment,
        serde_json::json!({
            "schema": "agent-routing-assessment/2",
            "independence": "eligible",
            "findings": "eligible",
            "clears": true,
            "qualifiers": [],
            "route_version": "2026.11.3",
            "reviewer": {"identities": ["gpt-5-5"], "effort": "high"},
            "authors": [{"identities": ["claude-sonnet-5-5"], "effort": "high"}],
        })
        .to_string(),
    )
    .unwrap();
    stdout(
        claude_reviewer(&assessed_repo, "auditor-assessed", audit_session)
            .args(["--model", ASTRA_READ, "audit", "assessed-contested"])
            .args(["--verdict", "approved", "--extent", "whole", "--assessment"])
            .arg(&assessment),
    );
    // Debt is discharged by the bound clearing audit (clearance untouched).
    let debt_list = json_stdout(
        assessed_repo
            .arc(&assessed_repo.root)
            .args(["debt-list", "--json"]),
    );
    assert!(
        debt_list["items"].as_array().unwrap().is_empty(),
        "assessed clearance must remain unchanged: {debt_list}"
    );
    // Assurance still reports the read as `model-contested` / `unknown`.
    let assessed_report = assurance(&assessed_fake, &assessed_repo, &["--stale"]);
    assert_eq!(
        standing(&assessed_report, &debt_id),
        "unknown",
        "{assessed_report}"
    );
    let assessed_row = row(&assessed_report, &debt_id);
    assert_eq!(assessed_row["debt"], "discharged", "{assessed_report}");
    assert_eq!(
        assessed_row["assurance"]["reason"], "model-contested",
        "{assessed_report}"
    );
    assert_eq!(
        assessed_row["reads"][0]["read_kind"], "clearing",
        "{assessed_report}"
    );
    assert_eq!(
        assessed_row["reads"][0]["unassessed_reason"], "model-contested",
        "{assessed_report}"
    );
    assert!(
        assessed_fake.calls().is_empty(),
        "{:?}",
        assessed_fake.calls()
    );
}
