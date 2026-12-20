use crate::common::*;
use std::os::fd::AsRawFd;

/// A repository declaring a slot pool of `size` whose slots retain `target`.
fn pool(size: u32, extra: &str) -> Repo {
    let repo = Repo::new();
    declare(&repo, size, extra);
    repo
}

fn declare(repo: &Repo, size: u32, extra: &str) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        format!("[slots]\nsize = {size}\nretain = [\"target\"]\n{extra}"),
    )
    .unwrap();
    fs::write(repo.root.join(".gitignore"), "target/\n*.local\n").unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "test: declare a slot pool"]);
}

fn slot(repo: &Repo, index: u32) -> PathBuf {
    repo.home
        .join(".worktrees/repo-slots")
        .join(format!("slot-{index:02}"))
}

/// Begin `slug` in a slot, returning the change and its checkout.
fn begin(repo: &Repo, slug: &str) -> (String, PathBuf) {
    let out = stdout(repo.arc(&repo.root).args(["begin", slug, "--slot"]));
    let change = opened_change_id(&out);
    let worktree = out
        .lines()
        .find_map(|line| line.strip_prefix("worktree: "))
        .unwrap();
    (change, PathBuf::from(worktree))
}

fn status(repo: &Repo) -> serde_json::Value {
    json_stdout(repo.arc(&repo.root).args(["slots", "status", "--json"]))
}

fn lease_of(repo: &Repo, index: usize) -> serde_json::Value {
    status(repo)["slots"][index]["lease"].clone()
}

fn detached(path: &Path) -> bool {
    !Command::new("git")
        .args(["symbolic-ref", "-q", "HEAD"])
        .current_dir(path)
        .status()
        .unwrap()
        .success()
}

/// Whether some process holds `slot`'s use lock.
fn use_lock_busy(slot: &Path) -> bool {
    let name = slot.file_name().unwrap().to_str().unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(slot.with_file_name(format!("{name}.use.lock")))
        .unwrap();
    // SAFETY: the test owns this regular file descriptor.
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

fn integrate(repo: &Repo, change: &str, worktree: &Path, extra: &[&str]) {
    repo.commit(worktree, "feature.txt", "feature\n", "feat: add a feature");
    stdout(repo.arc(worktree).args(["snapshot", change]));
    repo.arc(worktree)
        .args(["review", change, "--verdict", "approved"])
        .assert()
        .success();
    let mut command = repo.arc(&repo.root);
    command.args(["integrate", change]).args(extra);
    stdout(&mut command);
}

fn close_abandoned(repo: &Repo, change: &str) -> String {
    stdout(repo.arc(&repo.root).args(["close", change, "--abandoned"]))
}

/// Claim: a second change in a slot builds only the units its diff touches,
/// because the slot keeps its checkout and build between changes. Rejects a
/// slot that starts each change cold (a fresh checkout, or one whose build
/// was removed), where the untouched crate recompiles.
#[test]
fn second_change_in_a_slot_recompiles_only_what_its_diff_touches() {
    let repo = Repo::new();
    for (name, body) in [
        ("alpha", "pub fn alpha() -> u32 { 1 }\n"),
        ("beta", "pub fn beta() -> u32 { 2 }\n"),
    ] {
        fs::create_dir_all(repo.root.join(name).join("src")).unwrap();
        fs::write(
            repo.root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        fs::write(repo.root.join(name).join("src/lib.rs"), body).unwrap();
    }
    fs::write(
        repo.root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let lockfile = cargo(&repo.root, &["generate-lockfile", "--offline"]);
    assert!(
        lockfile.status.success(),
        "{}",
        String::from_utf8_lossy(&lockfile.stderr)
    );
    declare(&repo, 1, "");

    let (first, worktree) = begin(&repo, "first");
    fs::write(
        worktree.join("alpha/src/lib.rs"),
        "pub fn alpha() -> u32 { 10 }\n",
    )
    .unwrap();
    let built = cargo(&worktree, &["build", "--offline"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    integrate(&repo, &first, &worktree, &[]);

    let (second, again) = begin(&repo, "second");
    assert_eq!(again, worktree, "the second change did not reuse the slot");
    let _ = second;
    fs::write(
        again.join("beta/src/lib.rs"),
        "pub fn beta() -> u32 { 20 }\n",
    )
    .unwrap();
    let output = cargo(&again, &["build", "--offline", "--message-format", "json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fresh: std::collections::BTreeMap<String, bool> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .map(|message| {
            (
                message["target"]["name"].as_str().unwrap().to_string(),
                message["fresh"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        fresh.get("alpha"),
        Some(&true),
        "the untouched crate recompiled: {fresh:?}"
    );
    assert_eq!(
        fresh.get("beta"),
        Some(&false),
        "the changed crate did not rebuild: {fresh:?}"
    );
}

/// Cargo under the caller's own toolchain environment, building into the
/// checkout's `target`.
fn cargo(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO"))
        .args(args)
        .current_dir(cwd)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .output()
        .unwrap()
}

/// Claim: begin ranks a slot by its successful preparation at the target,
/// not by where its checkout stands. Rejects ranking by `HEAD` (which picks
/// the first slot, at the target but never prepared) and ranking that
/// ignores builds (which keeps slot order).
#[test]
fn begin_prefers_a_slot_built_at_the_target() {
    let repo = pool(
        3,
        "\n[prepare]\ncommand = 'test ! -e \"$HOME/fail-prepare\"'\n",
    );
    fs::write(repo.home.join("fail-prepare"), "").unwrap();
    let (cold, cold_path) = begin(&repo, "cold");
    fs::remove_file(repo.home.join("fail-prepare")).unwrap();
    let (warm, warm_path) = begin(&repo, "warm");
    assert_eq!(cold_path, slot(&repo, 1));
    assert_eq!(warm_path, slot(&repo, 2));
    close_abandoned(&repo, &cold);
    close_abandoned(&repo, &warm);
    let target = repo.head(&repo.root);
    assert_eq!(
        repo.head(&cold_path),
        target,
        "the unprepared slot left the target"
    );
    let slots = status(&repo);
    assert!(slots["slots"][0]["built"].is_null(), "{slots:#}");
    assert_eq!(slots["slots"][1]["built"]["revision"], target);

    let (_, chosen) = begin(&repo, "next");
    assert_eq!(
        chosen,
        slot(&repo, 2),
        "begin did not pick the slot built at the target"
    );
}

/// Claim: an exhausted pool refuses with its table and never hands out a
/// leased slot. Rejects reallocating the held slot to the second change.
#[test]
fn exhausted_pool_refuses_with_the_slot_table() {
    let repo = pool(1, "");
    let (first, _) = begin(&repo, "first");
    let token = lease_of(&repo, 0)["token"].clone();
    repo.arc(&repo.root)
        .args(["begin", "second", "--slot"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("no free slot")
                .and(predicates::str::contains("slot-01"))
                .and(predicates::str::contains(first.as_str()))
                .and(predicates::str::contains("waiting for slot warming").not()),
        );
    let lease = lease_of(&repo, 0);
    assert_eq!(lease["change_id"], first.as_str());
    assert_eq!(lease["token"], token);
    assert!(!git_out(&repo.root, &["branch", "--list", "arc/second"]).contains("second"));
}

/// Claim: integration keeps a slot's checkout and retained build, detaches
/// it at the landed commit, deletes the merged branch and frees the lease,
/// even under --cleanup. Rejects removing the checkout like an ordinary
/// worktree, or leaving it on the merged branch.
#[test]
fn integrate_cleanup_keeps_the_slot_detached_and_free() {
    let repo = pool(1, "");
    let (change, worktree) = begin(&repo, "landing");
    fs::create_dir_all(worktree.join("target")).unwrap();
    fs::write(worktree.join("target/build"), "retained\n").unwrap();
    integrate(&repo, &change, &worktree, &["--cleanup"]);
    assert!(
        worktree.join("target/build").is_file(),
        "the retained build was removed"
    );
    assert!(detached(&worktree), "the slot stayed on a branch");
    assert_eq!(repo.head(&worktree), repo.head(&repo.root));
    assert!(git_out(&repo.root, &["branch", "--list", "arc/landing"]).is_empty());
    assert!(lease_of(&repo, 0).is_null(), "the lease was not released");
    let events = stdout(repo.arc(&repo.root).args(["log", &change]));
    assert!(events.contains("slot-released"), "{events}");
}

/// Claim: `arc slots status` from a free, detached slot shows the pool even
/// when the pool declares an identity command. Rejects failing the read
/// because the checkout has no destination to confine that command by.
#[test]
fn status_from_a_detached_slot_shows_the_pool() {
    let repo = pool(1, "identity = 'printf fixed'\n");
    let (change, worktree) = begin(&repo, "passing");
    integrate(&repo, &change, &worktree, &["--cleanup"]);
    assert!(detached(&worktree), "the slot stayed on a branch");
    let slots = json_stdout(repo.arc(&worktree).args(["slots", "status", "--json"]));
    assert!(slots["slots"][0]["lease"].is_null(), "{slots}");
}

/// Claim: integration cannot take over a slot while a command uses it.
/// Rejects switching the checkout or advancing the target under shared use.
#[test]
fn integration_takeover_refuses_shared_slot_use_without_changing_checkout_or_target() {
    let repo = pool(1, "");
    let (change, worktree) = begin(&repo, "takeover");
    repo.commit(&worktree, "feature.txt", "feature\n", "feat: add a feature");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change, "--verdict", "approved"]),
    );
    git(&repo.root, &["switch", "--detach"]);
    let target = git_out(&repo.root, &["rev-parse", "master"]);
    let head = repo.head(&worktree);
    let branch = git_out(&worktree, &["symbolic-ref", "HEAD"]);
    let state_path = worktree.with_extension("json");
    let state = fs::read(&state_path).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(worktree.with_extension("use.lock"))
        .unwrap();
    // SAFETY: the test owns this regular file descriptor.
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_SH) }, 0);

    repo.arc(&repo.root)
        .args(["integrate", &change])
        .assert()
        .failure()
        .stderr(predicates::str::contains("in use"));
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), target);
    assert_eq!(repo.head(&worktree), head);
    assert_eq!(git_out(&worktree, &["symbolic-ref", "HEAD"]), branch);
    assert_eq!(fs::read(&state_path).unwrap(), state);
    assert!(!stdout(repo.arc(&repo.root).args(["log", &change])).contains("change-integrated"));
    drop(held);
    stdout(repo.arc(&repo.root).args(["integrate", &change]));
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), head);
    assert!(detached(&worktree));
    assert!(lease_of(&repo, 0).is_null());
}

/// Invariant I10: integrating when no worktree holds the target branch must
/// refuse rather than taking over a slot path whose checkout was replaced
/// outside Arc (missing pool admin/owner registration) or whose on-disk lease
/// token no longer matches the change.
/// Bad state rejected: (1) a leased slot removed and recreated externally at
/// the same path on the change branch, or (2) a leased slot whose on-disk
/// lease token changed, having that checkout switched onto the target branch.
#[test]
fn integration_takeover_refuses_replaced_or_stale_leased_slot() {
    // Case 1: slot checkout replaced externally at the same path without pool
    // admin/owner registration.
    let repo = pool(1, "");
    let (change, worktree) = begin(&repo, "replaced-slot");
    repo.commit(&worktree, "feature.txt", "feature\n", "feat: add a feature");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    stdout(
        repo.arc(&worktree)
            .args(["review", &change, "--verdict", "approved"]),
    );
    let branch = git_out(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let head = repo.head(&worktree);
    let target = git_out(&repo.root, &["rev-parse", "master"]);
    git(&repo.root, &["switch", "--detach"]);
    git(
        &repo.root,
        &["worktree", "remove", "--force", worktree.to_str().unwrap()],
    );
    git(
        &repo.root,
        &["worktree", "add", "-q", worktree.to_str().unwrap(), &branch],
    );
    let user_file = worktree.join("untracked-note.txt");
    fs::write(&user_file, "keep me\n").unwrap();

    repo.arc(&repo.root)
        .args(["integrate", &change])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no worktree has"));
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), target);
    assert_eq!(
        git_out(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
        branch
    );
    assert_eq!(repo.head(&worktree), head);
    assert_eq!(fs::read_to_string(&user_file).unwrap(), "keep me\n");

    // Case 2: real slot checkout still on the change branch, but the on-disk
    // lease token no longer matches the change's recorded slot token.
    let stale_repo = pool(1, "");
    let (stale_change, stale_wt) = begin(&stale_repo, "stale-token-slot");
    stale_repo.commit(&stale_wt, "stale.txt", "stale\n", "feat: add stale feature");
    stdout(stale_repo.arc(&stale_wt).args(["snapshot", &stale_change]));
    stdout(
        stale_repo
            .arc(&stale_wt)
            .args(["review", &stale_change, "--verdict", "approved"]),
    );
    let stale_branch = git_out(&stale_wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let stale_head = stale_repo.head(&stale_wt);
    let stale_target = git_out(&stale_repo.root, &["rev-parse", "master"]);
    git(&stale_repo.root, &["switch", "--detach"]);

    let state_path = stale_wt.with_extension("json");
    let mut slot_state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    slot_state["lease"]["token"] = serde_json::Value::String("01STALETOKEN00000000000000".into());
    fs::write(&state_path, serde_json::to_vec_pretty(&slot_state).unwrap()).unwrap();

    stale_repo
        .arc(&stale_repo.root)
        .args(["integrate", &stale_change])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no worktree has"));
    assert_eq!(
        git_out(&stale_repo.root, &["rev-parse", "master"]),
        stale_target
    );
    assert_eq!(
        git_out(&stale_wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
        stale_branch
    );
    assert_eq!(stale_repo.head(&stale_wt), stale_head);
}

/// Exercise an interrupted begin both before and after its lease event.
/// A refused recovery must preserve the event set and the entire slot state.
fn refused_open_recovery(reason: &str) {
    for (phase, recorded) in [("leasing", false), ("switching", false), ("recorded", true)] {
        let repo = pool(1, "");
        let (change, worktree) = begin(&repo, "interrupted");
        let events = repo
            .root
            .join(".git/arc/changes")
            .join(&change)
            .join("events");
        if !recorded {
            for entry in fs::read_dir(&events).unwrap() {
                let path = entry.unwrap().path();
                let event: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                if event["event_type"] == "slot-leased" {
                    fs::remove_file(path).unwrap();
                }
            }
            assert!(!stdout(repo.arc(&repo.root).args(["log", &change])).contains("slot-leased"));
        }
        let state_path = worktree.with_extension("json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        state["phase"] = phase.into();
        let owner = state["owner"].clone();
        if reason == "ownership" {
            state["owner"]["token"] = "foreign-owner".into();
        }
        fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(worktree.with_extension("use.lock"))
            .unwrap();
        if reason == "in use" {
            // SAFETY: the test owns this regular file descriptor.
            assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_SH) }, 0);
        } else if reason == "uncommitted" {
            fs::write(worktree.join("README.md"), "unfinished work\n").unwrap();
        } else if reason == "branch" {
            git(&worktree, &["switch", "--detach"]);
        }
        let before = fs::read(&state_path).unwrap();
        let event_count = fs::read_dir(&events).unwrap().count();
        let head = repo.head(&worktree);
        let dirt = git_out(&worktree, &["status", "--porcelain"]);
        repo.arc(&repo.root)
            .args([
                "slots",
                "recover",
                "1",
                "--token",
                state["lease"]["token"].as_str().unwrap(),
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains(reason));
        assert_eq!(fs::read(&state_path).unwrap(), before);
        assert_eq!(fs::read_dir(&events).unwrap().count(), event_count);
        assert_eq!(repo.head(&worktree), head);
        assert_eq!(git_out(&worktree, &["status", "--porcelain"]), dirt);
        drop(held);
        state["owner"] = owner;
        fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
        if reason == "uncommitted" {
            git(&worktree, &["restore", "README.md"]);
        } else if reason == "branch" {
            git(&worktree, &["switch", "arc/interrupted"]);
        }
        for _ in 0..2 {
            stdout(repo.arc(&repo.root).args([
                "slots",
                "recover",
                "1",
                "--token",
                state["lease"]["token"].as_str().unwrap(),
            ]));
            assert_eq!(status(&repo)["slots"][0]["phase"], "recorded");
            assert_eq!(
                fs::read_dir(&events).unwrap().count(),
                event_count + usize::from(!recorded)
            );
        }
    }
}

/// Claim: open-change recovery refuses shared use before recording a lease.
/// Rejects appending an event or advancing the phase while a command runs.
#[test]
fn open_change_recovery_refuses_busy_checkout_without_bookkeeping() {
    refused_open_recovery("in use");
}

/// Claim: open-change recovery requires a clean checkout before bookkeeping.
/// Rejects finalizing an interrupted begin over uncommitted source edits.
#[test]
fn open_change_recovery_refuses_dirty_checkout_without_bookkeeping() {
    refused_open_recovery("uncommitted");
}

/// Claim: open-change recovery requires the checkout's recorded owner.
/// Rejects finalizing a lease for a checkout whose owner token disagrees.
#[test]
fn open_change_recovery_refuses_unowned_checkout_without_bookkeeping() {
    refused_open_recovery("ownership");
}

/// Claim: recovery requires the checkout to hold the open change's branch.
/// Rejects recording a lease merely because its path matches the change.
#[test]
fn open_change_recovery_refuses_wrong_branch_without_bookkeeping() {
    refused_open_recovery("branch");
}

/// Claim: abandoning a change with source edits keeps its slot leased and
/// begin skips it, while a clean abandoned slot is detached and free.
/// Rejects releasing a slot that holds uncommitted work.
#[test]
fn abandoned_slot_is_released_only_when_clean() {
    let repo = pool(2, "");
    let (dirty, dirty_path) = begin(&repo, "dirty");
    fs::write(dirty_path.join("notes.txt"), "work in progress\n").unwrap();
    let out = close_abandoned(&repo, &dirty);
    assert!(out.contains("kept slot slot-01"), "{out}");
    assert_eq!(lease_of(&repo, 0)["change_id"], dirty.as_str());
    let (_, next) = begin(&repo, "next");
    assert_eq!(next, slot(&repo, 2), "begin took the dirty slot");

    let repo = pool(1, "");
    let (clean, clean_path) = begin(&repo, "clean");
    close_abandoned(&repo, &clean);
    assert!(detached(&clean_path));
    assert!(lease_of(&repo, 0).is_null());
    let (_, again) = begin(&repo, "again");
    assert_eq!(again, clean_path);
}

/// Claim: an ignored file outside `retain` left by the previous change makes
/// begin refuse, naming the slot and the file, and keep the lease. Rejects
/// silently inheriting the previous change's ignored inputs.
#[test]
fn ignored_input_outside_retain_refuses_reuse() {
    let repo = pool(1, "");
    let (first, path) = begin(&repo, "first");
    fs::write(path.join("cabal.project.local"), "flags: -debug\n").unwrap();
    close_abandoned(&repo, &first);
    assert!(lease_of(&repo, 0).is_null());
    repo.arc(&repo.root)
        .args(["begin", "second", "--slot"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("cabal.project.local")
                .and(predicates::str::contains("slot-01"))
                .and(predicates::str::contains("arc slots recover")),
        );
    assert!(detached(&path), "begin switched a refused slot");
    assert!(
        !lease_of(&repo, 0).is_null(),
        "the refused slot's lease was dropped"
    );
}

/// Claim: a pool root belongs to one repository; a second clone configured
/// with the same root refuses without touching the first's checkout or
/// lease. Rejects a clone with the same history taking over the slot.
#[test]
fn second_clone_sharing_a_root_refuses() {
    let shared = TempDir::new().unwrap();
    let root = shared.path().join("pool");
    let extra = format!("root = {:?}\n", root.to_str().unwrap());
    let first = pool(1, &extra);
    let second = pool(1, &extra);
    let mut command = first.arc(&first.root);
    let out = stdout(
        command
            .env_remove("ARC_SANDBOX")
            .args(["begin", "one", "--slot"]),
    );
    let worktree = root.join("slot-01");
    assert!(
        out.contains(&format!("worktree: {}", worktree.display())),
        "{out}"
    );
    let head = first.head(&worktree);
    let state = fs::read(root.join("slot-01.json")).unwrap();

    second
        .arc(&second.root)
        .env_remove("ARC_SANDBOX")
        .args(["begin", "two", "--slot"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("belongs to the repository"));
    assert_eq!(first.head(&worktree), head);
    assert_eq!(fs::read(root.join("slot-01.json")).unwrap(), state);
    assert_eq!(
        git_out(&worktree, &["symbolic-ref", "--short", "HEAD"]),
        "arc/one"
    );
}

/// Claim: a gate's descendant keeps the slot in use after the arc that ran
/// the gate is killed, even when it detached and closed every descriptor,
/// and release waits for it to exit. Rejects a use lock that ends with the
/// launching arc or the gate's own shell.
#[test]
fn killed_launcher_keeps_the_slot_in_use_until_descendants_exit() {
    let repo = pool(1, "");
    let (change, path) = begin(&repo, "held");
    repo.commit(&path, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&path).args(["snapshot", &change]));
    let home = repo.home.display().to_string();
    let grandchild = format!(
        "import os, time\nos.closerange(0, 65536)\nopen({home:?} + '/grand.pid', 'w').write(str(os.getpid()))\n\
         deadline = time.time() + 120\n\
         while not os.path.exists({home:?} + '/go') and time.time() < deadline:\n    time.sleep(0.05)\n"
    );
    fs::write(repo.home.join("grand.py"), grandchild).unwrap();
    let gate = format!(
        "( setsid python3 {home}/grand.py & ) ; while ! test -s {home}/grand.pid; do sleep 0.05; done; \
         sleep 1; : > {home}/gate-exiting"
    );
    let mut launcher = spawn_arc(&repo, &path, &["verify", &change, "--command", &gate]);
    let pid_file = repo.home.join("grand.pid");
    let deadline = Instant::now() + Duration::from_secs(30);
    while fs::read_to_string(&pid_file).map_or(true, |text| text.is_empty()) {
        assert!(
            Instant::now() < deadline,
            "the gate never started its grandchild"
        );
        thread::sleep(Duration::from_millis(20));
    }
    launcher.kill().unwrap();
    wait_for_exit(&mut launcher);
    // Past the gate shell's own exit, only the detached grandchild remains.
    let exiting = repo.home.join("gate-exiting");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !exiting.exists() {
        assert!(Instant::now() < deadline, "the gate shell never finished");
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(500));
    assert!(
        use_lock_busy(&path),
        "the slot was freed while the grandchild runs"
    );

    let out = close_abandoned(&repo, &change);
    assert!(out.contains("kept slot slot-01"), "{out}");
    repo.arc(&repo.root)
        .args(["begin", "next", "--slot"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no free slot"));

    fs::write(repo.home.join("go"), "").unwrap();
    let deadline = Instant::now() + HANG_BOUND;
    while use_lock_busy(&path) {
        assert!(
            Instant::now() < deadline,
            "the slot stayed in use after its grandchild exited"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let token = lease_of(&repo, 0)["token"].as_str().unwrap().to_string();
    stdout(
        repo.arc(&repo.root)
            .args(["slots", "release", "slot-01", "--token", &token]),
    );
    let (_, again) = begin(&repo, "next");
    assert_eq!(again, path);
}

/// Claim: a changed identity discards the retained build before the next
/// change uses it, through `invalidate` when declared and otherwise by
/// removing the `retain` paths; an unchanged identity keeps it. Rejects a
/// slot that hands an incompatible build to the next change.
#[test]
fn identity_change_makes_the_next_build_cold() {
    for invalidate in [false, true] {
        let extra = if invalidate {
            "identity = 'cat \"$HOME/toolchain\"'\ninvalidate = 'rm -rf target && printf ran > \"$HOME/invalidated\"'\n"
        } else {
            "identity = 'cat \"$HOME/toolchain\"'\n"
        };
        let repo = pool(1, extra);
        fs::write(repo.home.join("toolchain"), "one\n").unwrap();
        let build = |path: &Path| {
            fs::create_dir_all(path.join("target")).unwrap();
            fs::write(path.join("target/stamp"), "built\n").unwrap();
        };
        let (first, path) = begin(&repo, "first");
        build(&path);
        close_abandoned(&repo, &first);
        let (second, path) = begin(&repo, "second");
        assert!(
            path.join("target/stamp").is_file(),
            "an unchanged identity lost its build"
        );
        close_abandoned(&repo, &second);

        fs::write(repo.home.join("toolchain"), "two\n").unwrap();
        let out = stdout(repo.arc(&repo.root).args(["begin", "third", "--slot"]));
        assert!(out.contains("identity changed"), "{out}");
        assert!(
            !path.join("target/stamp").exists(),
            "the next build would be warm"
        );
        assert_eq!(
            repo.home.join("invalidated").is_file(),
            invalidate,
            "invalidate ran {}",
            if invalidate { "never" } else { "undeclared" }
        );
    }
}

/// Claim: an identity change refuses when the build lives in a project
/// directory arc does not own and no invalidate command is declared.
#[test]
fn identity_change_refuses_external_storage_without_invalidate() {
    let repo = pool(
        1,
        "identity = 'cat \"$HOME/toolchain\"'\n\n[prepare]\nmode = 'path-stable'\ndirectory = '../../external-build'\n",
    );
    fs::write(repo.home.join("toolchain"), "one\n").unwrap();
    let (first, _) = begin(&repo, "first");
    close_abandoned(&repo, &first);
    fs::write(repo.home.join("toolchain"), "two\n").unwrap();
    repo.arc(&repo.root)
        .args(["begin", "second", "--slot"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not arc's to clear"));
}

/// Claim: `[slots] default = true` makes begin lease a slot for a worktree
/// checkout without --slot, and release and recover refuse an obsolete
/// token.
#[test]
fn default_pool_and_obsolete_tokens() {
    let repo = pool(1, "default = true\n");
    let out = stdout(repo.arc(&repo.root).args(["begin", "implicit"]));
    let change = opened_change_id(&out);
    assert!(
        out.contains(&format!("worktree: {}", slot(&repo, 1).display())),
        "{out}"
    );
    for verb in ["release", "recover"] {
        repo.arc(&repo.root)
            .args(["slots", verb, "slot-01", "--token", "stale"])
            .assert()
            .failure()
            .stderr(predicates::str::contains("obsolete"));
    }
    let token = lease_of(&repo, 0)["token"].as_str().unwrap().to_string();
    repo.arc(&repo.root)
        .args(["slots", "release", "slot-01", "--token", &token])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "holds open change {change}"
        )));
}

/// Claim: a gate in a slot records its command's own exit through the
/// holder, and a background child left in its process group neither delays
/// completion nor outlives it. Rejects a holder whose exit stands in for the
/// command's, or one that keeps the gate waiting on its group.
#[test]
fn gates_in_a_slot_record_their_command_exit() {
    let repo = pool(1, "");
    let (change, path) = begin(&repo, "gates");
    repo.commit(&path, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&path).args(["snapshot", &change]));
    repo.arc(&path)
        .args(["verify", &change, "--command", "exit 3"])
        .assert()
        .stdout(predicates::str::contains("verification: Fail"));
    let marker = repo.home.join("background.pid");
    let started = Instant::now();
    repo.arc(&path)
        .args([
            "verify",
            &change,
            "--command",
            &format!(
                "sleep 60 >/dev/null 2>&1 & echo $! > {}; exit 0",
                marker.display()
            ),
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("verification: Pass"));
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the gate waited on its background child"
    );
    let pid = fs::read_to_string(&marker).unwrap();
    let alive = Path::new(&format!("/proc/{}", pid.trim())).exists()
        && !fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
            .unwrap_or_default()
            .contains(") Z ");
    assert!(!alive, "the gate's background child outlived it");
    assert!(
        !use_lock_busy(&path),
        "the finished gate left the slot in use"
    );
}

/// The `arc slots recover` command a refusal printed, as a shell line.
fn recover_command(stderr: &str) -> String {
    let start = stderr.find("`arc slots recover ").expect(stderr) + 1;
    let end = start + stderr[start..].find('`').unwrap();
    stderr[start..end].to_string()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Claim: `arc slots warm` builds the best free slot that is not built at
/// the target, including a cold slot whose checkout already stands there,
/// skips a slot whose matching build is at the target, records `built` and
/// frees the slot, and runs at the lowest CPU priority. Rejects treating a
/// checkout at the target as warm, re-warming a current slot, and a warm
/// that leaves its slot leased.
#[test]
fn warm_builds_the_best_stale_free_slot() {
    let repo = pool(
        2,
        "warm = '{ nice; ionice 2>/dev/null || echo none; } > \"$HOME/warm-$(basename \"$PWD\")\"'\n",
    );
    let (first, worktree) = begin(&repo, "first");
    integrate(&repo, &first, &worktree, &[]);
    let target = repo.head(&repo.root);
    assert_eq!(repo.head(&worktree), target);
    assert!(status(&repo)["slots"][0]["built"].is_null());

    let out = stdout(repo.arc(&repo.root).args(["slots", "warm"]));
    assert!(
        out.contains("warmed slot-01"),
        "the cold slot at the target was skipped: {out}"
    );
    let slots = status(&repo);
    assert_eq!(slots["slots"][0]["built"]["revision"], target);
    assert!(
        slots["slots"][0]["lease"].is_null(),
        "the warm kept its lease"
    );
    assert_eq!(slots["slots"][0]["phase"], "free");
    assert!(detached(&worktree));
    let priority = fs::read_to_string(repo.home.join("warm-slot-01")).unwrap();
    let mut lines = priority.lines();
    assert_eq!(
        lines.next(),
        Some("19"),
        "the warm ran at a normal priority"
    );
    assert!(
        matches!(lines.next(), Some("idle" | "none")),
        "the warm ran outside the idle I/O class: {priority}"
    );

    let out = stdout(repo.arc(&repo.root).args(["slots", "warm"]));
    assert!(
        out.contains("warmed slot-02"),
        "the current slot was warmed again: {out}"
    );
    assert_eq!(status(&repo)["slots"][1]["built"]["revision"], target);
    assert!(detached(&slot(&repo, 2)));
    let out = stdout(repo.arc(&repo.root).args(["slots", "warm"]));
    assert!(out.contains("nothing to warm"), "{out}");

    repo.commit(&repo.root, "next.txt", "next\n", "feat: move the target");
    let moved = repo.head(&repo.root);
    let out = stdout(repo.arc(&repo.root).args(["slots", "warm", "--limit", "2"]));
    assert!(
        out.contains("warmed slot-01") && out.contains("warmed slot-02"),
        "{out}"
    );
    let slots = status(&repo);
    for index in 0..2 {
        assert_eq!(slots["slots"][index]["built"]["revision"], moved);
    }
}

/// Hold the warm command or its shared preparation cache until released.
fn blocked_warm(size: u32, preparing: bool) -> (Repo, Child, fs::File) {
    let block =
        r#"exec 3<"$HOME/warm-go"; touch "$HOME/warm-started"; timeout 60 cat <&3 >/dev/null"#;
    let config = if preparing {
        format!(
            r#"warm = 'true'
[prepare]
mode = "path-stable"
command = 'if [ "${{ARC_WORKTREE_PATH##*/}}" = slot-01 ] && [ ! -e "$HOME/warm-started" ]; then {block}; else touch "$HOME/began"; fi'
"#
        )
    } else {
        format!("warm = '{block}'\n")
    };
    let repo = pool(size, &config);
    assert!(Command::new("mkfifo")
        .arg(repo.home.join("warm-go"))
        .status()
        .unwrap()
        .success());
    let release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(repo.home.join("warm-go"))
        .unwrap();
    let mut warm = spawn_arc_keeping_stderr(&repo, &repo.root, &["slots", "warm"], "warmer");
    wait_until("the warm command starts", || {
        assert!(
            warm.try_wait().unwrap().is_none(),
            "{}",
            child_stderr(&mut warm)
        );
        repo.home.join("warm-started").exists()
    });
    (repo, warm, release)
}

fn finish_warm(release: fs::File, warm: &mut Child) {
    drop(release);
    assert!(wait_for_exit(warm).success(), "{}", child_stderr(warm));
}

/// Use the contention notice as a barrier: the warmer cannot finish before
/// the other process reaches the operation under test.
fn waiting_begin(repo: &Repo, reason: &str) -> Child {
    let mut child =
        spawn_arc_keeping_stderr(repo, &repo.root, &["begin", "next", "--slot"], "beginner");
    let mut reader = BufReader::new(child.stderr.as_mut().unwrap());
    let mut seen = String::new();
    while !seen.contains(reason) {
        if reader.read_line(&mut seen).unwrap() == 0 {
            panic!("begin exited before {reason}: {seen}");
        }
    }
    child
}

/// A successful warm hands off only after release. The new lease and
/// checkout must match begin's target even when the warm built another tip.
#[test]
fn begin_waits_for_warm_release_and_switches_to_its_own_target() {
    let (repo, mut warm, release) = blocked_warm(1, false);
    let token = lease_of(&repo, 0)["token"].clone();
    repo.commit(&repo.root, "new", "new", "test: advance target");
    let mut child = waiting_begin(&repo, "waiting for slot warming");
    assert_eq!(lease_of(&repo, 0)["token"], token);
    finish_warm(release, &mut warm);
    assert!(
        wait_for_exit(&mut child).success(),
        "{}",
        child_stderr(&mut child)
    );
    assert_ne!(lease_of(&repo, 0)["token"], token);
    assert_eq!(repo.head(&slot(&repo, 1)), repo.head(&repo.root));
    assert_eq!(
        git_out(&slot(&repo, 1), &["branch", "--show-current"]),
        "arc/next"
    );
}

/// A change can release a different slot while a warm is running.
#[test]
fn begin_rechecks_a_change_that_closed_during_the_wait() {
    let (repo, mut warm, release) = blocked_warm(2, false);
    let (active, path) = begin(&repo, "beside");
    let mut child = waiting_begin(&repo, "waiting for slot warming");
    close_abandoned(&repo, &active);
    assert!(
        wait_for_exit_within(&mut child, Duration::from_secs(15)).success(),
        "{}",
        child_stderr(&mut child)
    );
    assert_eq!(git_out(&path, &["branch", "--show-current"]), "arc/next");
    assert!(use_lock_busy(&slot(&repo, 1)));
    finish_warm(release, &mut warm);
}

#[test]
fn begin_refuses_a_target_that_moves_during_warm_handoff() {
    let (repo, mut warm, release) = blocked_warm(1, false);
    let mut child = waiting_begin(&repo, "waiting for slot warming");
    repo.commit(&repo.root, "new", "new", "test: advance target");
    finish_warm(release, &mut warm);
    assert!(!wait_for_exit(&mut child).success());
    assert!(child_stderr(&mut child).contains("target moved"));
    assert!(lease_of(&repo, 0).is_null());
    assert!(git_out(&repo.root, &["branch", "--list", "arc/next"]).is_empty());
}

/// A wakeup grants no authority. A failed dirty warm keeps its original
/// lease. A clean release whose owner was replaced cannot be reused either.
#[test]
fn begin_rechecks_dirty_and_unowned_warm_checkouts() {
    for dirty in [true, false] {
        let (repo, mut warm, release) = blocked_warm(1, false);
        let path = slot(&repo, 1);
        let token = lease_of(&repo, 0)["token"].clone();
        let mut child = waiting_begin(&repo, "waiting for slot warming");
        if dirty {
            fs::write(path.join("unfinished"), "work").unwrap();
        } else {
            let record = path.with_extension("json");
            let mut state: serde_json::Value =
                serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
            state["owner"]["token"] = "foreign-owner".into();
            fs::write(&record, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
        }
        drop(release);
        assert_eq!(wait_for_exit(&mut warm).success(), !dirty);
        assert!(!wait_for_exit(&mut child).success());
        let stderr = child_stderr(&mut child);
        if dirty {
            assert!(stderr.contains("no free slot"), "{stderr}");
            assert_eq!(lease_of(&repo, 0)["token"], token);
            assert_eq!(fs::read_to_string(path.join("unfinished")).unwrap(), "work");
        } else {
            assert!(
                stderr.contains("arc reuses only a checkout it owns"),
                "{stderr}"
            );
        }
        assert!(detached(&path));
        assert!(git_out(&repo.root, &["branch", "--list", "arc/next"]).is_empty());
    }
}

#[test]
fn begin_waits_for_shared_preparation_on_the_other_free_slot() {
    let (repo, mut warm, release) = blocked_warm(2, true);
    let mut child = waiting_begin(&repo, "waiting for shared preparation cache");
    assert!(!repo.home.join("began").exists());
    finish_warm(release, &mut warm);
    assert!(
        wait_for_exit(&mut child).success(),
        "{}",
        child_stderr(&mut child)
    );
    assert!(repo.home.join("began").exists());
    assert_eq!(lease_of(&repo, 1)["branch"], "arc/next");
    assert!(lease_of(&repo, 0).is_null());
}

#[test]
fn busy_preparation_cache_timeout_leaves_no_lease_or_branch() {
    let (repo, mut warm, release) = blocked_warm(2, true);
    let mut child =
        spawn_arc_keeping_stderr(&repo, &repo.root, &["begin", "next", "--slot"], "beginner");
    assert!(!wait_for_exit_within(&mut child, Duration::from_secs(15)).success());
    let stderr = child_stderr(&mut child);
    finish_warm(release, &mut warm);
    assert!(
        stderr.contains("preparation cache lease is busy"),
        "{stderr}"
    );
    assert!(!stderr.contains("slots recover"), "{stderr}");
    assert!(lease_of(&repo, 1).is_null());
    assert!(git_out(&repo.root, &["branch", "--list", "arc/next"]).is_empty());
    begin(&repo, "next");
}

/// A running warm keeps its slot exclusively. Begin takes another free
/// slot immediately, then refuses with the table when warming outlasts
/// the wait. Neither lease can be displaced.
#[test]
fn a_running_warm_holds_its_slot_against_begin() {
    let (repo, mut warm, release) = blocked_warm(2, false);
    let target = repo.head(&repo.root);
    assert!(use_lock_busy(&slot(&repo, 1)));

    let token = lease_of(&repo, 0)["token"].clone();
    repo.arc(&repo.root)
        .args(["begin", "beside", "--slot"])
        .assert()
        .success()
        .stderr(predicates::str::contains("waiting for slot warming").not());
    let active = lease_of(&repo, 1);
    assert_eq!(active["branch"], "arc/beside");
    repo.arc(&repo.root)
        .args(["begin", "crowded", "--slot"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("no free slot")
                .and(predicates::str::contains("waiting for slot warming")),
        );
    assert_eq!(lease_of(&repo, 0)["token"], token);
    assert_eq!(lease_of(&repo, 1), active);

    finish_warm(release, &mut warm);
    let slots = status(&repo);
    assert_eq!(slots["slots"][0]["built"]["revision"], target);
    assert!(slots["slots"][0]["lease"].is_null());
    let (_, next) = begin(&repo, "next");
    assert_eq!(next, slot(&repo, 1));
}

/// Claim: a failing warm keeps its lease, reports the failure and the
/// recovery command, and records no build; that command frees the slot.
/// Rejects a failed warm that frees its slot or records it as built.
#[test]
fn a_failing_warm_keeps_its_lease_until_recovered() {
    let repo = pool(1, "warm = 'exit 7'\n");
    let output = repo
        .arc(&repo.root)
        .args(["slots", "warm"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("exited 7"), "{stderr}");
    let slots = status(&repo);
    assert_eq!(slots["slots"][0]["phase"], "warming", "{slots:#}");
    assert!(
        !slots["slots"][0]["lease"].is_null(),
        "the failed warm freed its slot"
    );
    assert!(
        slots["slots"][0]["built"].is_null(),
        "the failed warm recorded a build"
    );
    repo.arc(&repo.root)
        .args(["begin", "blocked", "--slot"])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("no free slot")
                .and(predicates::str::contains("waiting for slot warming").not()),
        );
    assert_eq!(lease_of(&repo, 0), slots["slots"][0]["lease"]);

    stdout(&mut repo.arc_shell(&repo.root, &recover_command(&stderr)));
    let slots = status(&repo);
    assert!(slots["slots"][0]["lease"].is_null());
    assert_eq!(slots["slots"][0]["phase"], "free");
    assert!(detached(&slot(&repo, 1)));
    let (_, again) = begin(&repo, "again");
    assert_eq!(again, slot(&repo, 1));
}

/// Claim: without `[slots] warm`, warming refuses naming the key.
#[test]
fn warm_without_a_command_refuses_naming_the_key() {
    let repo = pool(1, "");
    repo.arc(&repo.root)
        .args(["slots", "warm"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("`warm` in [slots]"));
}

/// Claim: with `warm_after_integrate`, a successful integration starts one
/// detached warm when no slot is in use and none while a slot's use lock is
/// held; without the key it starts none. Rejects warming beside a running
/// gate, warming unasked, and starting more than one warm.
#[test]
fn warm_after_integrate_starts_one_warm_only_when_no_slot_is_in_use() {
    let warm = "warm = 'printf x >> \"$HOME/warm-runs\"'\n";
    let repo = pool(2, warm);
    let (change, worktree) = begin(&repo, "unasked");
    integrate(&repo, &change, &worktree, &[]);
    thread::sleep(Duration::from_secs(1));
    assert!(
        !repo.home.join("warm-runs").exists(),
        "a warm started unasked"
    );

    let repo = pool(2, &format!("{warm}warm_after_integrate = true\n"));
    let root = repo.home.join(".worktrees/repo-slots");
    let (change, worktree) = begin(&repo, "busy");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("slot-02.use.lock"))
        .unwrap();
    // SAFETY: the test owns this regular file descriptor.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH) }, 0);
    repo.commit(&worktree, "busy.txt", "busy\n", "feat: busy");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    repo.arc(&worktree)
        .args(["review", &change, "--verdict", "approved"])
        .assert()
        .success();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &change]));
    assert!(out.contains("no warm started: slot-02 is in use"), "{out}");
    thread::sleep(Duration::from_secs(1));
    assert!(
        !repo.home.join("warm-runs").exists(),
        "a warm started beside a running command"
    );
    drop(lock);

    let (change, worktree) = begin(&repo, "idle");
    repo.commit(&worktree, "idle.txt", "idle\n", "feat: idle");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    repo.arc(&worktree)
        .args(["review", &change, "--verdict", "approved"])
        .assert()
        .success();
    let out = stdout(repo.arc(&repo.root).args(["integrate", &change]));
    assert_eq!(
        out.matches("started `arc slots warm --limit 1`").count(),
        1,
        "{out}"
    );
    let log = root.join("warm.log");
    wait_until("the started warm finishes", || {
        fs::read_to_string(&log).is_ok_and(|text| text.contains("warmed slot-"))
    });
    assert_eq!(
        fs::read_to_string(repo.home.join("warm-runs")).unwrap(),
        "x",
        "more than one warm ran"
    );
}

/// Claim: a gate in a slot after a warm reuses the warmed build: every unit
/// of a fixture workspace is fresh, so warming filled the storage the gate
/// consumes. Rejects a warm that builds anywhere but the slot's own build.
#[test]
fn gates_after_a_warm_reuse_the_warmed_build() {
    let repo = Repo::new();
    for (name, body) in [
        ("alpha", "pub fn alpha() -> u32 { 1 }\n"),
        ("beta", "pub fn beta() -> u32 { 2 }\n"),
    ] {
        fs::create_dir_all(repo.root.join(name).join("src")).unwrap();
        fs::write(
            repo.root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        fs::write(repo.root.join(name).join("src/lib.rs"), body).unwrap();
    }
    fs::write(
        repo.root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let lockfile = cargo(&repo.root, &["generate-lockfile", "--offline"]);
    assert!(lockfile.status.success());
    let cargo = format!(
        "env -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR {:?} build --offline",
        env!("CARGO")
    );
    declare(&repo, 1, &format!("warm = '{cargo}'\n"));

    let out = stdout(repo.arc(&repo.root).args(["slots", "warm"]));
    assert!(out.contains("warmed slot-01"), "{out}");
    let (change, worktree) = begin(&repo, "after-warm");
    assert_eq!(worktree, slot(&repo, 1));
    repo.commit(&worktree, "NOTES.md", "notes\n", "docs: notes");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    let units = repo.home.join("units.json");
    stdout(repo.arc(&worktree).args([
        "verify",
        &change,
        "--command",
        &format!("{cargo} --message-format json > {}", units.display()),
    ]));
    let fresh: std::collections::BTreeMap<String, bool> = fs::read_to_string(&units)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .map(|message| {
            (
                message["target"]["name"].as_str().unwrap().to_string(),
                message["fresh"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        fresh.get("alpha").zip(fresh.get("beta")),
        Some((&true, &true)),
        "the gate rebuilt what the warm built: {fresh:?}"
    );
}

/// Claim: `arc slots status` before the pool exists reports the declared
/// pool as not yet created and succeeds. Rejects failing on the absent root.
#[test]
fn status_before_the_pool_exists_reports_it_declared() {
    let repo = pool(2, "");
    let out = stdout(repo.arc(&repo.root).args(["slots", "status"]));
    assert!(out.contains("declared and not yet created"), "{out}");
    let json = status(&repo);
    assert_eq!(json["created"], false);
    assert_eq!(json["size"], 2);
}

/// Claim: a change's slot is named by `arc status` and `arc show`, and
/// `arc slots status` names the change holding each lease with its state.
/// Rejects a kept checkout that reads like an ordinary worktree.
#[test]
fn status_and_show_name_the_slot_and_its_holder() {
    let repo = pool(1, "");
    let (change, _) = begin(&repo, "named");
    let report = json_stdout(repo.arc(&repo.root).args(["status", &change, "--json"]));
    assert_eq!(report["slot"]["slot"], "slot-01");
    assert_eq!(report["slot"]["released"], false);
    let shown = stdout(repo.arc(&repo.root).args(["show", &change]));
    assert!(shown.contains("- Slot: slot-01"), "{shown}");
    let slots = stdout(repo.arc(&repo.root).args(["slots", "status"]));
    assert!(
        slots.contains(&format!("by change {change} (named, open)")),
        "{slots}"
    );
    assert_eq!(status(&repo)["slots"][0]["holder"]["state"], "open");
    close_abandoned(&repo, &change);
    let shown = stdout(repo.arc(&repo.root).args(["show", &change]));
    assert!(shown.contains("(released)"), "{shown}");
}

/// Claim: while a gate command is still running under the subreaper holder,
/// exited orphaned grandchildren are reaped promptly so process-group probes
/// observe their exit. Rejects a holder that leaves dead orphans as zombies
/// until the main gate shell terminates.
#[test]
fn holder_reaps_orphaned_grandchild_while_gate_runs() {
    let repo = pool(1, "");
    let (change, path) = begin(&repo, "reap-orphan");
    repo.commit(&path, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&path).args(["snapshot", &change]));
    let script = r#"
import errno, os, subprocess, sys, time

child = subprocess.Popen(
    [
        sys.executable,
        "-c",
        "import os, subprocess, sys; "
        "os.setpgrp(); "
        "subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(0.05)']); "
        "sys.exit(0)",
    ],
    start_new_session=False,
)
pgid = child.pid
child.wait()
deadline = time.monotonic() + 3.0
while time.monotonic() < deadline:
    try:
        os.kill(-pgid, 0)
    except OSError as error:
        if error.errno == errno.ESRCH:
            sys.exit(0)
        raise
    time.sleep(0.02)
sys.stderr.write(f"orphaned grandchild kept process group {pgid} alive as zombie\n")
sys.exit(1)
"#;
    let probe = repo.home.join("reap_orphan.py");
    fs::write(&probe, script).unwrap();
    let gate = format!("python3 {}", probe.display());
    repo.arc(&path)
        .args(["verify", &change, "--command", &gate])
        .assert()
        .success();
}

/// Claim: gate commands run in a new session (`setsid`) detached from the
/// caller's session and controlling terminal so tools probing `/dev/tty` or
/// terminal attributes cannot suspend on `SIGTTIN`/`SIGTTOU`. Rejects a gate
/// placed only in a background process group inside the caller's session.
#[test]
fn gate_command_detaches_from_controlling_terminal() {
    let repo = pool(1, "");
    let (change, path) = begin(&repo, "detach-ctty");
    repo.commit(&path, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&path).args(["snapshot", &change]));
    let caller_sid = unsafe { libc::getsid(0) };
    assert!(caller_sid > 0, "caller sid unavailable: {caller_sid}");
    let out_file = repo.home.join("gate-session.txt");
    let script = format!(
        "import os\nopen({:?}, 'w').write(f'{{os.getsid(0)}} {{os.getpgrp()}}')\n",
        out_file.display().to_string()
    );
    let probe = repo.home.join("gate_session.py");
    fs::write(&probe, script).unwrap();
    let gate = format!("python3 {}", probe.display());
    repo.arc(&path)
        .args(["verify", &change, "--command", &gate])
        .assert()
        .success();
    let recorded = fs::read_to_string(&out_file).unwrap();
    let parts: Vec<i32> = recorded
        .split_whitespace()
        .map(|part| part.parse().unwrap())
        .collect();
    assert_eq!(parts.len(), 2, "unexpected session output: {recorded:?}");
    let (gate_sid, gate_pgrp) = (parts[0], parts[1]);
    assert_ne!(
        gate_sid, caller_sid,
        "gate stayed in caller's session ({caller_sid}) instead of detaching via setsid"
    );
    assert_eq!(
        gate_sid, gate_pgrp,
        "gate session leader ({gate_sid}) should lead its own process group ({gate_pgrp})"
    );
}
