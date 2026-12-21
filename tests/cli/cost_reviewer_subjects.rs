//! Every reviewer a ledger records is found. A subject recorded as
//! `harness:session:model#effort (label)` is the session it names, with the
//! model it declares; a bound session's own verdicts give it the reviewer
//! role beside the role its binding names; and a session-shaped subject
//! nothing on this machine locates, a Claude cloud session's included, is
//! still named, unmeasured, so the figures it would join say they are
//! incomplete. A commit view describes a session's figure with the word its
//! change's table uses, and a coverage reason reads as prose.
//! Every recording is written into the fixture's own home, named as its
//! harness names it.

use super::common::*;
use serde_json::{json, Value};

const LEAD: &str = "019a0000-0000-7000-8000-0000000000a1";
const REVIEWER: &str = "019a0000-0000-7000-8000-0000000000c1";
const EXECUTOR: &str = "019a0000-0000-4000-8000-0000000000e1";
/// A Codex session id no recording in the fixture's home holds.
const ELSEWHERE: &str = "019a0000-0000-7000-8000-0000000000f9";
/// A synthetic Claude cloud session id, shaped as Claude writes one.
const CLOUD: &str = "cse_FixtureCloudSessionAbc12";
/// A Codex session whose counters restart inside its recording.
const RESTARTED: &str = "019a0000-0000-7000-8000-0000000000d1";

fn write_lines(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(path, body).unwrap();
}

/// A Pi recording with one request of `input` uncached tokens, served by
/// `served-model`.
fn pi_recording(repo: &Repo, id: &str, input: u64) {
    let path = repo
        .home
        .join(".pi/agent/sessions/--fixture-project--")
        .join(format!("2026-01-01T10-00-00-000Z_{id}.jsonl"));
    write_lines(
        &path,
        &[
            json!({"type": "session", "version": 3, "id": id, "timestamp": "2026-01-01T10:00:00Z", "cwd": "/fixture/project"}),
            json!({"type": "message", "id": "user-1", "parentId": null, "timestamp": "2026-01-01T10:00:01Z",
                "message": {"role": "user", "timestamp": 1767261601000u64, "content": [{"type": "text", "text": "Work."}]}}),
            json!({"type": "message", "id": "assistant-1", "parentId": "user-1", "timestamp": "2026-01-01T10:00:02Z",
                "message": {"role": "assistant", "timestamp": 1767261602000u64, "provider": "fixture", "model": "served-model",
                    "usage": {"input": input, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": input,
                        "cost": {"total": 0.01}},
                    "content": [{"type": "text", "text": "Done."}]}}),
        ],
    );
}

/// A Codex rollout with one turn served by `model`, recording `input`
/// uncached tokens.
fn codex_recording(repo: &Repo, id: &str, model: &str, input: u64) {
    let path = repo
        .home
        .join(".codex/sessions/2026/01/01")
        .join(format!("rollout-2026-01-01T10-00-00-{id}.jsonl"));
    let usage = json!({"input_tokens": input, "cached_input_tokens": 0, "output_tokens": 50,
        "reasoning_output_tokens": 10, "total_tokens": input + 50});
    write_lines(
        &path,
        &[
            json!({"timestamp": "2026-01-01T10:00:00Z", "type": "session_meta", "payload": {"id": id, "session_id": id, "timestamp": "2026-01-01T10:00:00Z", "cwd": "/fixture/project", "model_provider": "fixture"}}),
            json!({"timestamp": "2026-01-01T10:00:01Z", "type": "turn_context", "payload": {"cwd": "/fixture/project", "model": model, "effort": "high"}}),
            json!({"timestamp": "2026-01-01T10:00:02Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Work."}]}}),
            json!({"timestamp": "2026-01-01T10:00:03Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}}),
            json!({"timestamp": "2026-01-01T10:00:04Z", "type": "event_msg", "payload": {"type": "token_count", "info": {
                "total_token_usage": usage, "last_token_usage": usage, "model_context_window": 1000}, "rate_limits": null}}),
            json!({"timestamp": "2026-01-01T10:00:05Z", "type": "event_msg", "payload": {"type": "task_complete"}}),
        ],
    );
}

/// A Codex rollout of two turns whose cumulative counters restart at the
/// second: its total falls from `5000 + 50` to `100 + 50`.
fn codex_restarted_recording(repo: &Repo, id: &str) {
    let path = repo
        .home
        .join(".codex/sessions/2026/01/01")
        .join(format!("rollout-2026-01-01T10-00-00-{id}.jsonl"));
    let usage = |input: u64| {
        json!({"input_tokens": input, "cached_input_tokens": 0, "output_tokens": 50,
            "reasoning_output_tokens": 10, "total_tokens": input + 50})
    };
    let mut lines = vec![
        json!({"timestamp": "2026-01-01T10:00:00Z", "type": "session_meta", "payload": {"id": id, "session_id": id, "timestamp": "2026-01-01T10:00:00Z", "cwd": "/fixture/project", "model_provider": "fixture"}}),
    ];
    for (turn, (total, last)) in [(5000, 5000), (100, 100)].into_iter().enumerate() {
        let at = |second: usize| format!("2026-01-01T10:0{turn}:0{second}Z");
        lines.extend([
            json!({"timestamp": at(1), "type": "turn_context", "payload": {"cwd": "/fixture/project", "model": "review-model", "effort": "high"}}),
            json!({"timestamp": at(2), "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Review."}]}}),
            json!({"timestamp": at(3), "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Reviewed."}]}}),
            json!({"timestamp": at(4), "type": "event_msg", "payload": {"type": "token_count", "info": {
                "total_token_usage": usage(total), "last_token_usage": usage(last), "model_context_window": 1000}, "rate_limits": null}}),
            json!({"timestamp": at(5), "type": "event_msg", "payload": {"type": "task_complete"}}),
        ]);
    }
    write_lines(&path, &lines);
}

fn event_id(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .expect("command output should contain an event id")
        .to_string()
}

fn acting(repo: &Repo, cwd: &Path, harness: &str, session: &str) -> AssertCommand {
    let mut command = repo.arc(cwd);
    command
        .env("ARC_HARNESS", harness)
        .env("ARC_SESSION", session)
        .env_remove("ARC_ACTOR");
    command
}

fn lead(repo: &Repo, cwd: &Path) -> AssertCommand {
    acting(repo, cwd, "pi", LEAD)
}

/// A change the lead opened and snapshotted, with `message` as its one
/// commit's message. Returns the change and its worktree.
fn snapshotted(repo: &Repo, slug: &str, message: &str) -> (String, PathBuf) {
    let change = opened_change_id(&stdout(lead(repo, &repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(&worktree, &format!("{slug}.txt"), "x\n", message);
    stdout(lead(repo, &worktree).args(["snapshot", slug]));
    (change, worktree)
}

/// The lead approves and integrates `slug`.
fn integrate(repo: &Repo, worktree: &Path, slug: &str) {
    lead(repo, worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    lead(repo, &repo.root)
        .args(["integrate", slug])
        .assert()
        .success();
}

/// The lead records the approving audit `subject` performed on `change`.
fn audit_for(repo: &Repo, change: &str, subject: &str) {
    lead(repo, &repo.root)
        .args([
            "audit",
            change,
            "--verdict",
            "approved",
            "--on-behalf-of",
            subject,
        ])
        .assert()
        .success();
}

/// The lead dispatches `change` through `route` and binds the run to the
/// Codex `EXECUTOR` as its implementer. Returns the dispatch.
fn bind_implementer(repo: &Repo, change: &str, route: &str) -> String {
    let dispatch = event_id(&stdout(lead(repo, &repo.root).args([
        "run",
        "dispatch",
        "--route",
        route,
        "--worktree",
        "/work/run",
        "--change",
        change,
    ])));
    stdout(repo.arc(&repo.root).args([
        "run",
        "bind",
        &dispatch,
        "--executor-harness",
        "codex",
        "--executor-session",
        EXECUTOR,
    ]));
    dispatch
}

fn end_run(repo: &Repo, dispatch: &str) {
    stdout_any_status(repo.arc(&repo.root).args([
        "run",
        "end",
        dispatch,
        "--outcome",
        "completed",
    ]));
}

fn report(repo: &Repo, change: &str) -> Value {
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["run", "cost", "show", "--json", change]),
    );
    assert_eq!(report["schema"], "arc-cost/1", "{report}");
    report
}

fn session<'a>(report: &'a Value, key: &str) -> Option<&'a Value> {
    report["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == key)
}

fn session_keys(report: &Value) -> Vec<String> {
    let mut keys: Vec<String> = report["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["key"].as_str().map(str::to_string))
        .collect();
    keys.sort_unstable();
    keys
}

fn table_row<'a>(report: &'a Value, key: &str) -> &'a Value {
    report["table"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == key)
        .unwrap_or_else(|| panic!("no table row {key}: {report:#}"))
}

fn commit_view(repo: &Repo, worktree: &Path) -> Value {
    let commit = git_out(worktree, &["rev-parse", "HEAD"]);
    json_stdout(
        repo.arc(&repo.root)
            .args(["run", "cost", "show", "--commit", &commit, "--json"]),
    )
}

fn commit_role<'a>(view: &'a Value, trailer: &str) -> &'a Value {
    view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["trailer"] == trailer)
        .unwrap_or_else(|| panic!("no {trailer} row: {view:#}"))
}

fn outside_session<'a>(report: &'a Value, key: &str) -> Option<&'a Value> {
    report["coverage"]["assignment"]["outside"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            format!(
                "{}:{}",
                row["harness"].as_str().unwrap(),
                row["session"].as_str().unwrap()
            ) == key
        })
}

/// Claim: a subject recorded as `pi:<session>:<model>#<effort> (<label>)`
/// is the Pi session it names: a participant measured from its recording,
/// attributed to the model the subject declares, and the session a
/// `Reviewed-by` trailer naming that model finds. Rejects splitting the
/// subject at its first colon only, which reads the model and label as part
/// of the id, locates nothing, and leaves the reviewer and its consumption
/// out of the view and the trailer at `no session recorded`.
#[test]
fn a_subject_with_a_model_suffix_is_the_session_it_names() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    pi_recording(&repo, REVIEWER, 900);
    let (change, worktree) = snapshotted(
        &repo,
        "suffixed",
        "feat: suffixed\n\nReviewed-by: pi:declared-model#medium",
    );
    integrate(&repo, &worktree, "suffixed");
    audit_for(
        &repo,
        &change,
        &format!("pi:{REVIEWER}:declared-model#medium (correctness reviewer)"),
    );

    let view = report(&repo, &change);
    let key = format!("pi:{REVIEWER}");
    let row = session(&view, &key).unwrap_or_else(|| panic!("no reviewer row: {view:#}"));
    assert_eq!(row["kind"], "participant", "{row:#}");
    assert_eq!(row["roles"], json!(["reviewer"]), "{row:#}");
    assert_eq!(row["measurement"]["source"], "fresh", "{row:#}");
    assert_eq!(row["agent"], "pi:declared-model#medium", "{row:#}");
    assert_eq!(row["agent_source"], "events", "{row:#}");

    let commit = commit_view(&repo, &worktree);
    let reviewed = commit_role(&commit, "Reviewed-by");
    assert_eq!(reviewed["status"], "recorded", "{reviewed:#}");
    let sessions = reviewed["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{reviewed:#}");
    assert_eq!(sessions[0]["key"], key, "{reviewed:#}");
    assert_eq!(sessions[0]["model_source"], "events", "{reviewed:#}");
}

/// Claim: an executor a dispatch bound as implementer that recorded a
/// verdict of its own holds the reviewer role beside its implementer role,
/// in the table and for a `Reviewed-by` trailer naming the model its verdict
/// declared. Rejects taking an executor's roles from its binding alone,
/// which lists it as `implementer` only and reads that trailer as `no
/// session recorded`.
#[test]
fn a_bound_implementer_s_own_verdict_answers_a_reviewed_by_trailer() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    codex_recording(&repo, EXECUTOR, "impl-model", 5000);
    let (change, worktree) = snapshotted(
        &repo,
        "self-reviewed",
        "feat: self-reviewed\n\nReviewed-by: codex:review-model#xhigh",
    );
    let dispatch = bind_implementer(&repo, &change, "codex:impl-model#high");
    acting(&repo, &worktree, "codex", EXECUTOR)
        .args([
            "review",
            "self-reviewed",
            "--verdict",
            "approved",
            "--model",
            "review-model#xhigh",
        ])
        .assert()
        .success();
    end_run(&repo, &dispatch);
    integrate(&repo, &worktree, "self-reviewed");

    let view = report(&repo, &change);
    let key = format!("codex:{EXECUTOR}");
    let row = session(&view, &key).unwrap_or_else(|| panic!("no executor row: {view:#}"));
    assert_eq!(row["kind"], "executor", "{row:#}");
    assert_eq!(row["roles"], json!(["implementer", "reviewer"]), "{row:#}");
    let text = stdout(repo.arc(&repo.root).args(["run", "cost", "show", &change]));
    assert!(
        text.lines()
            .any(|line| line.contains("impl,review") && line.contains(&EXECUTOR[..8])),
        "{text}"
    );

    let commit = commit_view(&repo, &worktree);
    let reviewed = commit_role(&commit, "Reviewed-by");
    assert_eq!(reviewed["status"], "recorded", "{reviewed:#}");
    let sessions = reviewed["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{reviewed:#}");
    assert_eq!(sessions[0]["key"], key, "{reviewed:#}");
    assert_eq!(sessions[0]["kind"], "executor", "{reviewed:#}");
    assert_eq!(sessions[0]["model_source"], "events", "{reviewed:#}");
}

/// Claim: a bound implementer's own snapshot is the work its binding gave
/// it and makes it no reviewer, so a `Reviewed-by` trailer naming its model
/// finds nobody. Rejects reading a snapshot as a reviewer's for a bound
/// session, which credits the implementer with reviewing its own patchset.
#[test]
fn a_bound_implementer_s_own_snapshot_makes_it_no_reviewer() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    codex_recording(&repo, EXECUTOR, "impl-model", 5000);
    let change = opened_change_id(&stdout(
        lead(&repo, &repo.root).args(["begin", "own-snapshot"]),
    ));
    let worktree = repo.home.join(".worktrees/repo-own-snapshot");
    repo.commit(
        &worktree,
        "own-snapshot.txt",
        "x\n",
        "feat: own snapshot\n\nReviewed-by: codex:impl-model#high",
    );
    let dispatch = bind_implementer(&repo, &change, "codex:impl-model#high");
    acting(&repo, &worktree, "codex", EXECUTOR)
        .args(["snapshot", "own-snapshot", "--model", "impl-model#high"])
        .assert()
        .success();
    end_run(&repo, &dispatch);
    integrate(&repo, &worktree, "own-snapshot");

    let view = report(&repo, &change);
    let row = session(&view, &format!("codex:{EXECUTOR}")).unwrap();
    assert_eq!(row["roles"], json!(["implementer"]), "{row:#}");
    let commit = commit_view(&repo, &worktree);
    let reviewed = commit_role(&commit, "Reviewed-by");
    assert_eq!(reviewed["status"], "no-session-recorded", "{reviewed:#}");
    assert!(reviewed.get("unestablished").is_none(), "{reviewed:#}");
}

/// Claim: a subject whose id is shaped as its harness shapes a session id,
/// and that nothing on this machine locates, is named as an unmeasured
/// participant with the reason `not located on this machine`, and the
/// change's total says it is incomplete. A subject naming a model, or a
/// plain name nothing locates, still adds no row. Rejects dropping the
/// unlocated session, which reports the lead's figure as the change's whole
/// consumption, and rejects naming every unlocated subject, which lists a
/// model or a label as a session.
#[test]
fn a_session_subject_nothing_locates_is_named_unmeasured() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    let (change, worktree) = snapshotted(&repo, "elsewhere", "feat: elsewhere");
    integrate(&repo, &worktree, "elsewhere");
    let subject = format!("codex:{ELSEWHERE}");
    audit_for(&repo, &change, &subject);
    audit_for(&repo, &change, "codex:gpt-6.1-sol");
    audit_for(&repo, &change, "pi:review-lane");

    let view = report(&repo, &change);
    assert_eq!(
        session_keys(&view),
        vec![subject.clone(), format!("pi:{LEAD}")],
        "{view:#}"
    );
    let row = session(&view, &subject).unwrap();
    assert_eq!(row["kind"], "participant", "{row:#}");
    assert_eq!(row["measurement"]["status"], "unmeasured", "{row:#}");
    let outside =
        outside_session(&view, &subject).unwrap_or_else(|| panic!("no outside entry: {view:#}"));
    assert_eq!(
        outside["reason"], "not located on this machine",
        "{outside:#}"
    );
    assert_eq!(view["table"]["total"]["status"], "withheld", "{view:#}");
    assert_eq!(
        table_row(&view, &subject)["status"],
        "unmeasured",
        "{view:#}"
    );
}

/// Claim: a Claude cloud session recorded as a subject, `claude:cse_…`,
/// names a session: nothing on this machine holds its recording, so it is
/// an unmeasured participant, `not located on this machine`, and the
/// change's total is withheld. Rejects reading only UUIDs as Claude session
/// ids, which drops the cloud reviewer and reports the lead's figure as the
/// change's whole consumption.
#[test]
fn a_claude_cloud_session_subject_nothing_locates_is_named_unmeasured() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    let (change, worktree) = snapshotted(&repo, "cloud", "feat: cloud");
    integrate(&repo, &worktree, "cloud");
    let subject = format!("claude:{CLOUD}");
    audit_for(&repo, &change, &subject);

    let view = report(&repo, &change);
    assert_eq!(
        session_keys(&view),
        vec![subject.clone(), format!("pi:{LEAD}")],
        "{view:#}"
    );
    let outside =
        outside_session(&view, &subject).unwrap_or_else(|| panic!("no outside entry: {view:#}"));
    assert_eq!(
        outside["reason"], "not located on this machine",
        "{outside:#}"
    );
    assert_eq!(view["table"]["total"]["status"], "withheld", "{view:#}");
}

/// Claim: a commit view names each session's figure with the one status
/// word the change's table gives its row, in its JSON `status` and on its
/// text line, and keeps the measurement status beside it. Rejects printing
/// the measurement status in its place, which gives the same figure another
/// word than the table's.
#[test]
fn a_commit_view_states_a_session_s_figure_as_the_table_does() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    codex_recording(&repo, REVIEWER, "review-model", 5000);
    let (change, worktree) = snapshotted(
        &repo,
        "worded",
        "feat: worded\n\nReviewed-by: codex:review-model#high",
    );
    integrate(&repo, &worktree, "worded");
    audit_for(&repo, &change, &format!("codex:{REVIEWER}"));

    let key = format!("codex:{REVIEWER}");
    let commit = commit_view(&repo, &worktree);
    let table_status = table_row(&commit["cost"], &key)["status"].clone();
    let measurement = session(&commit["cost"], &key).unwrap()["measurement"]["status"].clone();
    assert_ne!(
        table_status, measurement,
        "the fixture's figure must tell the two apart"
    );
    let reviewed = commit_role(&commit, "Reviewed-by");
    let entry = &reviewed["sessions"][0];
    assert_eq!(entry["key"], key, "{reviewed:#}");
    assert_eq!(entry["status"], table_status, "{reviewed:#}");
    assert_eq!(entry["measurement"], measurement, "{reviewed:#}");

    let sha = git_out(&worktree, &["rev-parse", "HEAD"]);
    let text = stdout(
        repo.arc(&repo.root)
            .args(["run", "cost", "show", "--commit", &sha]),
    );
    let line = format!("participant {key}  {}", table_status.as_str().unwrap());
    assert!(
        text.lines().any(|held| held.trim() == line),
        "{line}\n{text}"
    );
}

/// Claim: a figure whose counters restarted inside the session names that
/// in words, `the counters cover only what followed their last reset, not
/// the whole session`. Rejects a reason that interpolates the kebab
/// coverage name, `the counters cover the since-reset, …`.
#[test]
fn a_counter_reset_reads_as_prose() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    codex_restarted_recording(&repo, RESTARTED);
    let (change, worktree) = snapshotted(&repo, "restarted", "feat: restarted");
    integrate(&repo, &worktree, "restarted");
    audit_for(&repo, &change, &format!("codex:{RESTARTED}"));

    let view = report(&repo, &change);
    let row = session(&view, &format!("codex:{RESTARTED}")).unwrap();
    assert_eq!(row["measurement"]["coverage"], "since-reset", "{row:#}");
    let reasons = &row["measurement"]["reasons"];
    assert!(
        reasons.as_array().unwrap().iter().any(|reason| reason
            == "the counters cover only what followed their last reset, not the whole session"),
        "{reasons:#}"
    );
    let detail = stdout(
        repo.arc(&repo.root)
            .args(["run", "cost", "show", "--detail", &change]),
    );
    assert!(!detail.contains("the since-reset"), "{detail}");
}

/// Every file under `dir` holding `from`, with `from` replaced by `to`;
/// returns how many held it.
fn rewrite_under(dir: &Path, from: &str, to: &str) -> usize {
    let mut rewritten = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rewritten += rewrite_under(&path, from, to);
        } else if let Ok(text) = fs::read_to_string(&path) {
            if text.contains(from) {
                fs::write(&path, text.replace(from, to)).unwrap();
                rewritten += 1;
            }
        }
    }
    rewritten
}

/// Claim: facts retained with a coverage reason in its kebab wording read
/// back in words once the recording is gone. Rejects passing the retained
/// string through, which prints `the counters cover the since-reset, …`.
#[test]
fn a_retained_kebab_coverage_reason_reads_as_prose() {
    let repo = Repo::new();
    pi_recording(&repo, LEAD, 7);
    codex_restarted_recording(&repo, RESTARTED);
    let (change, worktree) = snapshotted(&repo, "retained", "feat: retained");
    integrate(&repo, &worktree, "retained");
    audit_for(&repo, &change, &format!("codex:{RESTARTED}"));
    lead(&repo, &repo.root)
        .args(["run", "cost", "retain", &change])
        .assert()
        .success();
    let prose = "the counters cover only what followed their last reset, not the whole session";
    let kebab = "the counters cover the since-reset, not the whole session";
    let ledger = repo.root.join(".git/arc");
    rewrite_under(&ledger, prose, kebab);
    assert!(
        rewrite_under(&ledger, kebab, kebab) > 0,
        "the retained facts should hold the kebab wording"
    );
    fs::remove_dir_all(repo.home.join(".codex/sessions")).unwrap();

    let view = report(&repo, &change);
    let row = session(&view, &format!("codex:{RESTARTED}")).unwrap();
    assert_eq!(row["measurement"]["source"], "retained", "{row:#}");
    let reasons = row["measurement"]["reasons"].as_array().unwrap();
    assert!(reasons.iter().any(|reason| reason == prose), "{reasons:#?}");
    assert!(
        !reasons.iter().any(|reason| reason == kebab),
        "{reasons:#?}"
    );
}
