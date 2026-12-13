use crate::common::*;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;

struct Signal(fs::File);

impl Signal {
    fn new(path: &Path) -> Self {
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo borrows a NUL-terminated fixture path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        Self(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap(),
        )
    }

    fn wait(&mut self) {
        let mut ready = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll borrows one initialized descriptor with a bounded wait.
        assert_eq!(
            unsafe { libc::poll(&mut ready, 1, HANG_BOUND.as_millis() as i32) },
            1,
            "fixture signal never arrived"
        );
        self.0.read_exact(&mut [0]).unwrap();
    }

    fn send(&mut self) {
        self.0.write_all(b"x").unwrap();
    }
}

fn lock_name() -> String {
    format!("s7-{}", ulid::Ulid::new())
}

fn lock_path(repo: &Repo, name: &str) -> PathBuf {
    let root = repo.home.join(".local/ai/arc/exclusive");
    fs::create_dir_all(&root).unwrap();
    root.join(format!(
        "{}.lock",
        hex::encode(Sha256::digest(name.as_bytes()))
    ))
}

fn elapsed_event(duration: Duration) {
    // SAFETY: timerfd_create returns an owned descriptor; settime borrows an
    // initialized one-shot timer and does not retain the structure.
    let timer = unsafe {
        let fd = libc::timerfd_create(libc::CLOCK_MONOTONIC, libc::TFD_CLOEXEC);
        assert!(fd >= 0);
        let settings = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: duration.as_secs() as i64,
                tv_nsec: duration.subsec_nanos() as i64,
            },
        };
        assert_eq!(
            libc::timerfd_settime(fd, 0, &settings, std::ptr::null_mut()),
            0
        );
        fs::File::from_raw_fd(fd)
    };
    (&timer).read_exact(&mut [0; 8]).unwrap();
}

fn wait_until_released(repo: &Repo, name: &str) {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path(repo, name))
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = thread::spawn(move || {
        file.lock().unwrap();
        drop(file);
        tx.send(()).unwrap();
    });
    rx.recv_timeout(HANG_BOUND)
        .expect("holder retained the lock after its descendants exited");
    waiter.join().unwrap();
}

fn declare(repo: &Repo, command: &str, extra: &str) {
    repo.redeclare_gates(&format!("[gates.unit]\ncommand = {command:?}\n{extra}"));
}

fn begin(repo: &Repo, name: &str) {
    stdout(repo.arc(&repo.root).args(["begin", name, "--no-worktree"]));
}

fn evidence(repo: &Repo, name: &str) -> serde_json::Value {
    let view = json_stdout(repo.arc(&repo.root).args(["show", name, "--json"]));
    view["verifications"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone()
}

fn waiting(child: &mut Child) -> thread::JoinHandle<String> {
    let stderr = child.stderr.take().unwrap();
    thread::spawn(move || {
        let mut text = String::new();
        BufReader::new(stderr).read_to_string(&mut text).unwrap();
        text
    })
}

fn shared_spawn(repo: &Repo, home: &Path, args: &[&str]) -> Child {
    let mut command = Command::new(arc_binary());
    let fixture = repo.fixture_env(AssertCommand::new("true"), &repo.root);
    command
        .current_dir(&repo.root)
        .args(args)
        .envs(
            fixture
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .env("ARC_SANDBOX", home)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in fixture.get_envs() {
        if value.is_none() {
            command.env_remove(key);
        }
    }
    command.spawn().unwrap()
}

/// Claim: equal exclusive names serialize commands across projects and checkouts,
/// and the second receipt charges only command execution to run_ms. Rejects a
/// repository-scoped lock, overlapping commands, missing owner details, or charging wait.
#[test]
fn exclusive_serializes_projects_and_separates_wait_from_run() {
    let name = lock_name();
    let first = Repo::new();
    let second = Repo::new();
    let ready_path = first.home.join("ready");
    let release_path = first.home.join("release");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);
    let marker = first.home.join("active");
    let script = first.home.join("gate.py");
    fs::write(
        &script,
        format!(
            r#"import os,sys
marker={marker:?}
fd=os.open(marker,os.O_CREAT|os.O_EXCL|os.O_WRONLY)
os.close(fd)
if sys.argv[1]=='first':
    with open({ready_path:?},'wb',buffering=0) as f: f.write(b'x')
    with open({release_path:?},'rb',buffering=0) as f: f.read(1)
os.unlink(marker)
"#
        ),
    )
    .unwrap();
    declare(
        &first,
        &format!("python3 {} first", script.display()),
        &format!("exclusive={name:?}\n"),
    );
    declare(
        &second,
        &format!("python3 {} second", script.display()),
        &format!("exclusive={name:?}\n"),
    );
    begin(&first, "first");
    begin(&second, "second");
    let one = first.spawn_arc_piped(&first.root, &["verify", "--gate", "unit"]);
    ready.wait();
    let mut two = shared_spawn(&second, &first.home, &["verify", "--all"]);
    let stderr = two.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(stderr).lines() {
            let line = line.unwrap();
            if line.contains("waiting for exclusive") {
                let _ = tx.send(line.clone());
            }
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    let announced = rx.recv_timeout(HANG_BOUND);
    elapsed_event(Duration::from_millis(400));
    release.send();
    let one = one.wait_with_output().unwrap();
    let two = two.wait_with_output().unwrap();
    let stderr = reader.join().unwrap();
    assert!(
        one.status.success(),
        "{}",
        String::from_utf8_lossy(&one.stderr)
    );
    assert!(
        two.status.success(),
        "{stderr}\n{}",
        evidence(&second, "second")
    );
    let announced = announced.expect("waiter did not identify the exclusive holder");
    assert!(
        announced.contains(first.root.to_str().unwrap()),
        "{announced}"
    );
    assert!(
        announced.contains("change first-")
            && announced.contains("gate unit")
            && announced.contains("held for"),
        "{announced}"
    );
    let receipt = evidence(&second, "second");
    let wait = receipt["wait_ms"].as_u64().unwrap();
    let run = receipt["run_ms"].as_u64().unwrap();
    let duration = receipt["duration_ms"].as_u64().unwrap();
    assert!(wait >= 390, "exclusive wait missing: {receipt}");
    assert!(
        wait + run <= duration + 2,
        "exclusive wait charged to command: {receipt}"
    );
    eprintln!("overlap measurement: wait_ms={wait}, run_ms={run}");
}

/// Claim: admission expiry starts no command and records not-admitted with its
/// wait, including publication and candidates, not a failure or fabricated run time.
/// Rejects a failed run on expiry or another gate runner bypassing admission.
#[test]
fn exclusive_admission_expiry_is_unrun() {
    let name = lock_name();
    let repo = Repo::new();
    declare(
        &repo,
        "touch should-not-run",
        &format!("exclusive={name:?}\nadmission='150ms'\n"),
    );
    begin(&repo, "expiry");
    let lock_path = lock_path(&repo, &name);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .unwrap();
    // SAFETY: the fixture owns this descriptor.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    repo.arc(&repo.root)
        .args(["verify", "--gate", "unit"])
        .assert()
        .code(1);
    let receipt = evidence(&repo, "expiry");
    assert_eq!(
        receipt["result"], "not-admitted",
        "admission was recorded as gate failure: {receipt}"
    );
    assert!(receipt["wait_ms"].as_u64().unwrap() >= 140, "{receipt}");
    assert!(
        receipt["run_ms"].is_null(),
        "unrun command was timed: {receipt}"
    );
    assert!(!repo.root.join("should-not-run").exists());
    let publication =
        stdout_any_status(
            repo.arc(&repo.root)
                .args(["publication", "--target", "master"]),
        );
    assert!(
        publication.contains("publication gate unit: not-admitted"),
        "publication bypassed exclusive admission: {publication}"
    );
    repo.arc(&repo.root)
        .args(["brief", "expiry", "--body-file", "-"])
        .write_stdin("Exercise a declared gate.")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "candidate",
            "register",
            "--tree",
            "HEAD",
            "--brief",
            "expiry",
            "--producer",
            "fixture",
            "--id",
            "held",
        ])
        .assert()
        .success();
    let candidate = stdout_any_status(repo.arc(&repo.root).args(["candidate", "verify", "held"]));
    assert!(
        candidate.contains("gate unit: not-admitted"),
        "candidate bypassed exclusive admission: {candidate}"
    );
    drop(lock);
    // A timed-out helper must not acquire and retain a lock after its caller returns.
    repo.arc(&repo.root)
        .args(["verify", "--gate", "unit"])
        .assert()
        .success();
}

/// Claim: launcher death, command completion and timeout retain exclusivity while
/// a detached descendant lives, even if it closes all inherited descriptors. Rejects a
/// lock owned only by arc, the command leader, or a descendant's open descriptors.
#[test]
fn exclusive_survives_launcher_death_and_detached_children() {
    descendant_case("killed");
    descendant_case("normal");
    #[cfg(debug_assertions)]
    descendant_case("timeout");
}

fn descendant_case(mode: &str) {
    let name = lock_name();
    let first = Repo::new();
    let second = Repo::new();
    let mut ready = Signal::new(&first.home.join("ready"));
    let mut release = Signal::new(&first.home.join("release"));
    let done_path = first.home.join("done");
    let mut done = Signal::new(&done_path);
    let _leader_release = Signal::new(&first.home.join("leader-release"));
    let script = first.home.join("child.py");
    fs::write(
        &script,
        format!(
            r#"import os
if os.fork()==0:
    os.setsid()
    os.closerange(0,65536)
    with open({:?},'wb',buffering=0) as f: f.write(b'x')
    with open({:?},'rb',buffering=0) as f: f.read(1)
    os._exit(0)
with open({done_path:?},'wb',buffering=0) as f: f.write(b'x')
if {mode:?} != 'normal':
    with open({:?},'rb',buffering=0) as f: f.read(1)
"#,
            first.home.join("ready"),
            first.home.join("release"),
            first.home.join("leader-release")
        ),
    )
    .unwrap();
    declare(
        &first,
        &format!("python3 {}", script.display()),
        &format!(
            "exclusive={name:?}\n{}",
            if mode == "timeout" {
                "timeout='1s'\n"
            } else {
                ""
            }
        ),
    );
    declare(
        &second,
        "true",
        &format!("exclusive={name:?}\nadmission='200ms'\n"),
    );
    begin(&first, "parent");
    begin(&second, "child");
    let mut one = if mode == "timeout" {
        #[cfg(debug_assertions)]
        {
            spawn_arc_at_rendezvous(
                &first,
                &first.root,
                &["verify", "--gate", "unit"],
                "gate-command-spawned",
                &[],
            )
        }
        #[cfg(not(debug_assertions))]
        {
            unreachable!("timeout rendezvous requires debug assertions")
        }
    } else {
        first.spawn_arc_piped(&first.root, &["verify", "--gate", "unit"])
    };
    ready.wait();
    done.wait();
    if mode == "timeout" {
        elapsed_event(Duration::from_secs(1));
        #[cfg(debug_assertions)]
        release_lock_wait(&mut one);
    }
    if mode == "killed" {
        one.kill().unwrap();
        one.wait().unwrap();
    } else {
        let output = one.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(if mode == "timeout" { 1 } else { 0 }),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut two = shared_spawn(&second, &first.home, &["verify", "--gate", "unit"]);
    let text = waiting(&mut two);
    let output = two.wait_with_output().unwrap();
    release.send();
    let text = text.join().unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{mode}: exclusive lock released while detached child lived: {text}"
    );
    assert_eq!(evidence(&second, "child")["result"], "not-admitted");
    wait_until_released(&first, &name);
    let output = shared_spawn(&second, &first.home, &["verify", "--gate", "unit"])
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Claim: exclusive and admission do not change the check's evidence identity,
/// so delta selection reuses a pass after adding a lock. Rejects putting either
/// admission key into the declaration digest.
#[test]
fn exclusive_admission_keys_do_not_invalidate_evidence() {
    let name = lock_name();
    let repo = Repo::new();
    let script = repo.home.join("select.py");
    fs::write(&script, r#"import json,sys
print(json.dumps({'schema':'arc-gate-selection/1','complete':True,'request':json.load(sys.stdin),'gates':[]}))
"#).unwrap();
    let declaration = format!(
        "[gates.unit]\ncommand='true'\nselector='python3 {}'\n",
        script.display()
    );
    repo.redeclare_gates(&declaration);
    begin(&repo, "identity");
    repo.arc(&repo.root)
        .args(["verify", "--all"])
        .assert()
        .success();
    repo.commit(
        &repo.root,
        "README.md",
        "delta",
        "test: exercise declaration identity",
    );
    repo.arc(&repo.root)
        .args(["verify", "--all"])
        .assert()
        .success();
    let digest = || {
        let events = stdout(repo.arc(&repo.root).args([
            "events",
            "--change",
            "identity",
            "--type",
            "verification-reused",
        ]));
        let event: serde_json::Value =
            serde_json::from_str(events.lines().last().unwrap()).unwrap();
        event["delta"]["declaration"].as_str().unwrap().to_owned()
    };
    let before = digest();
    repo.commit(
        &repo.root,
        ".arc/gates.toml",
        &format!("{declaration}exclusive={name:?}\nadmission='2.5s'\n"),
        "test: add admission",
    );
    let output = stdout(repo.arc(&repo.root).args(["verify", "--all"]));
    assert_eq!(before, digest(), "admission keys changed evidence identity");
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        "identity",
        "--type",
        "verification-recorded",
    ]));
    assert_eq!(
        events.lines().count(),
        1,
        "admission keys invalidated evidence: {output}"
    );
    repo.arc(&repo.root)
        .args(["verify", "--all", "--rerun"])
        .assert()
        .success();
    assert!(
        repo.home.join(".local/ai/arc/exclusive").is_dir(),
        "change could not add a lock"
    );
}

/// Claim: a change cannot remove or rename the target's lock or loosen its
/// admission. Rejects execution without the target's lock after either edit.
#[test]
fn exclusive_target_lock_cannot_be_removed_or_renamed() {
    let name = lock_name();
    let repo = Repo::new();
    declare(
        &repo,
        "true",
        &format!("exclusive={name:?}\nadmission='150ms'\n"),
    );
    begin(&repo, "target-lock");
    let path = lock_path(&repo, &name);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    // SAFETY: the fixture owns the descriptor.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    for keys in [
        String::new(),
        format!("exclusive={:?}\nadmission='1s'\n", lock_name()),
    ] {
        repo.commit(
            &repo.root,
            ".arc/gates.toml",
            &format!("[gates.unit]\ncommand='true'\n{keys}"),
            "test: try to loosen admission",
        );
        repo.arc(&repo.root)
            .args(["verify", "--all", "--rerun"])
            .assert()
            .code(1);
        assert_eq!(
            evidence(&repo, "target-lock")["result"],
            "not-admitted",
            "target lock removed or renamed"
        );
    }
}

/// Claim: every measurement round takes the verification lock, reports wait apart
/// from command wall time, and writes no evidence or output artifacts. Rejects
/// unlocked measurements, a batch-wide lease overlapping a surviving descendant,
/// missing admission timing, and persistent capture during measurement.
#[test]
fn measurement_takes_exclusive_admission_for_each_transient_round() {
    let name = lock_name();
    let owner = Repo::new();
    let measured = Repo::new();
    let marker = owner.home.join("active");
    let owner_ready_path = owner.home.join("owner-ready");
    let owner_release_path = owner.home.join("owner-release");
    let descendant_release_path = owner.home.join("descendant-release");
    let mut owner_ready = Signal::new(&owner_ready_path);
    let mut owner_release = Signal::new(&owner_release_path);
    let mut descendant_release = Signal::new(&descendant_release_path);
    let owner_script = owner.home.join("owner.py");
    fs::write(
        &owner_script,
        format!(
            r#"import os
fd=os.open({marker:?},os.O_CREAT|os.O_EXCL|os.O_WRONLY)
os.close(fd)
with open({owner_ready_path:?},'wb',buffering=0) as f: f.write(b'x')
with open({owner_release_path:?},'rb',buffering=0) as f: f.read(1)
os.unlink({marker:?})
"#
        ),
    )
    .unwrap();
    let script = measured.home.join("measure.py");
    let counter = measured.home.join("round");
    fs::write(
        &script,
        format!(
            r#"import os,pathlib
fd=os.open({marker:?},os.O_CREAT|os.O_EXCL|os.O_WRONLY)
os.close(fd)
counter=pathlib.Path({counter:?})
round=int(counter.read_text())+1 if counter.exists() else 1
counter.write_text(str(round))
if round==1:
    r,w=os.pipe()
    if os.fork()==0:
        os.close(r)
        os.setsid()
        os.write(w,b'x')
        os.closerange(0,65536)
        with open({descendant_release_path:?},'rb',buffering=0) as f: f.read(1)
        os.unlink({marker:?})
        os._exit(0)
    os.close(w)
    os.read(r,1)
else: os.unlink({marker:?})
"#
        ),
    )
    .unwrap();
    let keys = format!("exclusive={name:?}\nadmission='5m'\n");
    declare(
        &owner,
        &format!("python3 {}", owner_script.display()),
        &keys,
    );
    declare(&measured, &format!("python3 {}", script.display()), &keys);
    begin(&owner, "owner");
    begin(&measured, "measured");
    let verifier = owner.spawn_arc_piped(&owner.root, &["verify", "--gate", "unit"]);
    owner_ready.wait();
    let before = crate::gate_reports::tree_bytes(&measured.root.join(".git/arc"));
    let mut measurement = shared_spawn(
        &measured,
        &owner.home,
        &["gates", "measure", "--runs", "2", "--gate", "unit"],
    );
    let stderr = measurement.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(stderr).lines() {
            let line = line.unwrap();
            if line.contains("waiting for exclusive") {
                let _ = tx.send(line.clone());
            }
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    let first_wait = rx.recv_timeout(HANG_BOUND);
    elapsed_event(Duration::from_millis(400));
    owner_release.send();
    let verified = verifier.wait_with_output().unwrap();
    let second_wait = rx.recv_timeout(HANG_BOUND);
    descendant_release.send();
    let output = measurement.wait_with_output().unwrap();
    let stderr = reader.join().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    assert!(
        output.status.success(),
        "measurement overlapped a lock holder: {text}\n{stderr}"
    );
    assert!(
        first_wait.is_ok() && second_wait.is_ok(),
        "measurement did not admit each round: {stderr}"
    );
    assert_eq!(fs::read_to_string(counter).unwrap(), "2");
    for round in [1, 2] {
        let prefix = format!("unit {round}/2: wall ");
        let line = text.lines().find(|line| line.starts_with(&prefix)).unwrap();
        assert!(
            line.contains("; wait "),
            "measurement omitted separate wait: {line}"
        );
        if round == 1 {
            let wait = line
                .split("; wait ")
                .nth(1)
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            let seconds = wait.strip_suffix('s').unwrap().parse::<f64>().unwrap();
            assert!(
                seconds >= 0.39,
                "measurement lost admission waiting: {line}"
            );
        }
    }
    assert!(text.contains("measured 2/2; not measured 0"), "{text}");
    assert_eq!(
        before,
        crate::gate_reports::tree_bytes(&measured.root.join(".git/arc")),
        "measurement recorded evidence or output artifacts"
    );
}

/// Claim: admission expiry and EX_TEMPFAIL leave rounds unmeasured with their
/// wait, outside wall and CPU statistics, and without ledger writes. Rejects
/// counting unadmitted attempts as failures or measurement samples.
#[test]
fn measurement_admission_expiry_is_unmeasured() {
    let repo = Repo::new();
    let name = lock_name();
    declare(
        &repo,
        "echo ran >> attempts; exit 75",
        &format!("exclusive={name:?}\nadmission='150ms'\n"),
    );
    begin(&repo, "unmeasured");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(&repo, &name))
        .unwrap();
    lock.lock().unwrap();
    let before = crate::gate_reports::tree_bytes(&repo.root.join(".git/arc"));
    for held in [true, false] {
        if !held {
            lock.unlock().unwrap();
        }
        let output = repo
            .arc(&repo.root)
            .args(["gates", "measure", "--runs", "2", "--gate", "unit"])
            .assert()
            .code(1)
            .get_output()
            .clone();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.contains("not measured (not-admitted); wait "))
                .count(),
            2,
            "admission was treated as a measurement failure: {text}"
        );
        assert!(!text.contains(": fail"), "{text}");
        assert!(
            text.contains(
                "wall median -, min -, max -, spread -; CPU median -; measured 0/2; not measured 2"
            ),
            "unadmitted rounds entered timing statistics: {text}"
        );
        // The target declares the same gate for both runs. Expired
        // admission skips it entirely, while the unlocked command declines
        // each round itself.
        let attempts = repo.root.join("attempts");
        if held {
            assert!(!attempts.exists());
        } else {
            assert_eq!(fs::read_to_string(attempts).unwrap(), "ran\nran\n");
        }
        assert_eq!(
            before,
            crate::gate_reports::tree_bytes(&repo.root.join(".git/arc")),
            "unmeasured admission wrote evidence or output artifacts"
        );
    }
}

fn spawn_stderr_channel(
    child: &mut Child,
) -> (
    std::sync::mpsc::Receiver<String>,
    thread::JoinHandle<String>,
) {
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(stderr).lines() {
            let line = line.unwrap();
            let _ = tx.send(line.clone());
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    (rx, handle)
}

fn recv_line_matching(
    rx: &std::sync::mpsc::Receiver<String>,
    predicate: impl Fn(&str) -> bool,
    context: &str,
) -> String {
    let deadline = Instant::now() + HANG_BOUND;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("timed out waiting for stderr line: {context}"));
        let line = rx
            .recv_timeout(remaining)
            .unwrap_or_else(|_| panic!("stderr closed or timed out before: {context}"));
        if predicate(&line) {
            return line;
        }
    }
}

/// Claim: a second process can inspect who holds an exclusive resource and who
/// is ahead in the queue (`request_id`, `role`, `owner`, `position`,
/// `deadline_at`, `arrival_seq`, `state`) through the read-only admission view,
/// and durable receipts transition through `waiting` -> `admitted` -> `finished`.
#[test]
fn second_process_inspects_holder_waiters_roles_and_deadlines() {
    let name = lock_name();
    let holder_repo = Repo::new();
    let waiter1_repo = Repo::new();
    let waiter2_repo = Repo::new();
    let ready_path = holder_repo.home.join("ready");
    let release_path = holder_repo.home.join("release");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);
    let script = holder_repo.home.join("gate.py");
    fs::write(
        &script,
        format!(
            r#"import sys
if sys.argv[1] == 'holder':
    with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    declare(
        &holder_repo,
        &format!("python3 {} holder", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    declare(
        &waiter1_repo,
        &format!("python3 {} waiter1", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    declare(
        &waiter2_repo,
        &format!("python3 {} waiter2", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    begin(&holder_repo, "holder");
    begin(&waiter1_repo, "waiter1");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();

    let mut two = shared_spawn(
        &waiter1_repo,
        &holder_repo.home,
        &["verify", "--gate", "unit"],
    );
    let (rx2, handle2) = spawn_stderr_channel(&mut two);
    let wait_line_2 = recv_line_matching(
        &rx2,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "waiter1 position 1 announcement",
    );
    assert!(wait_line_2.contains("role implementation"), "{wait_line_2}");
    assert!(wait_line_2.contains("deadline "), "{wait_line_2}");

    let mut three = shared_spawn(
        &waiter2_repo,
        &holder_repo.home,
        &["publication", "--target", "master"],
    );
    let (rx3, handle3) = spawn_stderr_channel(&mut three);
    let wait_line_3 = recv_line_matching(
        &rx3,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "waiter2 (landing) priority position 1 announcement",
    );
    assert!(wait_line_3.contains("role landing"), "{wait_line_3}");
    assert!(wait_line_3.contains("deadline "), "{wait_line_3}");
    // Waiter1 (implementation) wakes via inotify and observes demotion to position 2.
    recv_line_matching(
        &rx2,
        |line| line.contains("position 2, deadline "),
        "waiter1 demotion to position 2 after landing arrival",
    );

    // Inspect from a second, independent process (JSON + human + unfiltered).
    let view = json_stdout(holder_repo.arc(&holder_repo.root).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    assert_eq!(view["schema"], "arc-gate-admission/1", "{view}");
    let locks = view["locks"].as_array().unwrap();
    assert_eq!(locks.len(), 1, "{view}");
    let lock = &locks[0];
    assert_eq!(lock["name"], name, "{lock}");
    assert_eq!(lock["held"], true, "{lock}");
    assert!(lock["held_ms"].as_u64().is_some(), "{lock}");
    assert_eq!(
        lock["fairness"]["consecutive_priority_bypasses"], 0,
        "{lock}"
    );
    assert_eq!(lock["fairness"]["max_priority_bypasses"], 2, "{lock}");
    assert_eq!(lock["fairness"]["anti_starvation_due"], false, "{lock}");

    let holder = &lock["holder"];
    assert_eq!(holder["state"], "admitted", "{holder}");
    assert_eq!(holder["position"], 0, "{holder}");
    assert_eq!(holder["role"], "implementation", "{holder}");
    assert_eq!(holder["arrival_seq"], 1, "{holder}");
    assert!(
        holder["request_id"].as_str().unwrap().starts_with("adm-"),
        "{holder}"
    );
    assert!(holder["owner"]["pid"].as_u64().unwrap() > 0, "{holder}");
    assert!(
        holder["owner"]["pid_start_ticks"].as_u64().is_some(),
        "{holder}"
    );
    assert_eq!(holder["owner"]["gate"], "unit", "{holder}");
    assert!(
        holder["owner"]["change"]
            .as_str()
            .unwrap()
            .starts_with("holder-"),
        "{holder}"
    );
    assert!(holder["admitted_at"].as_str().is_some(), "{holder}");

    let waiters = lock["waiters"].as_array().unwrap();
    assert_eq!(waiters.len(), 2, "{lock}");
    assert_eq!(waiters[0]["state"], "waiting", "{waiters:?}");
    assert_eq!(waiters[0]["position"], 1, "{waiters:?}");
    assert_eq!(waiters[0]["arrival_seq"], 3, "{waiters:?}");
    assert_eq!(waiters[0]["role"], "landing", "{waiters:?}");
    assert_eq!(waiters[0]["owner"]["change"], "publication", "{waiters:?}");
    assert!(
        !waiters[0]["deadline_at"].as_str().unwrap().is_empty(),
        "{waiters:?}"
    );

    assert_eq!(waiters[1]["state"], "waiting", "{waiters:?}");
    assert_eq!(waiters[1]["position"], 2, "{waiters:?}");
    assert_eq!(waiters[1]["arrival_seq"], 2, "{waiters:?}");
    assert_eq!(waiters[1]["role"], "implementation", "{waiters:?}");
    assert!(
        waiters[1]["owner"]["change"]
            .as_str()
            .unwrap()
            .starts_with("waiter1-"),
        "{waiters:?}"
    );
    assert!(
        !waiters[1]["deadline_at"].as_str().unwrap().is_empty(),
        "{waiters:?}"
    );

    let human = stdout(
        holder_repo
            .arc(&holder_repo.root)
            .args(["gates", "admission", &name]),
    );
    assert!(human.contains("held by adm-"), "{human}");
    assert!(human.contains("waiting (2):"), "{human}");
    assert!(human.contains("#1 adm-"), "{human}");
    assert!(human.contains("#2 adm-"), "{human}");
    assert!(human.contains("role=landing"), "{human}");
    assert!(human.contains("deadline="), "{human}");

    let all_view =
        json_stdout(
            holder_repo
                .arc(&holder_repo.root)
                .args(["gates", "admission", "--json"]),
        );
    assert!(
        all_view["locks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == name),
        "{all_view}"
    );

    // Release the holder and confirm landing runs ahead of implementation, then both finish.
    release.send();
    let one_out = one.wait_with_output().unwrap();
    let two_out = two.wait_with_output().unwrap();
    let three_out = three.wait_with_output().unwrap();
    let stderr2 = handle2.join().unwrap();
    let stderr3 = handle3.join().unwrap();
    assert!(
        one_out.status.success(),
        "{}",
        String::from_utf8_lossy(&one_out.stderr)
    );
    assert!(two_out.status.success(), "{stderr2}");
    assert!(three_out.status.success(), "{stderr3}");
    assert!(stderr2.contains("position 1, deadline "), "{stderr2}");
    assert!(stderr2.contains("admitted after "), "{stderr2}");
    assert!(stderr3.contains("admitted after "), "{stderr3}");

    let after = json_stdout(holder_repo.arc(&holder_repo.root).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    let after_lock = &after["locks"][0];
    assert_eq!(after_lock["held"], false, "{after_lock}");
    assert!(after_lock["holder"].is_null(), "{after_lock}");
    assert!(
        after_lock["waiters"].as_array().unwrap().is_empty(),
        "{after_lock}"
    );
    assert_eq!(
        after_lock["fairness"]["consecutive_priority_bypasses"], 0,
        "{after_lock}"
    );
    assert_eq!(
        after_lock["fairness"]["total_priority_bypasses"], 1,
        "{after_lock}"
    );
    let recent = after_lock["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 3, "{after_lock}");
    for item in recent {
        assert_eq!(item["state"], "finished", "{item}");
        assert!(item["admitted_at"].as_str().is_some(), "{item}");
        assert!(item["finished_at"].as_str().is_some(), "{item}");
    }
    let landing_item = recent
        .iter()
        .find(|item| item["role"] == "landing")
        .unwrap();
    assert_eq!(landing_item["priority_bypass"], true, "{landing_item}");
    let impl_waiter = recent.iter().find(|item| item["arrival_seq"] == 2).unwrap();
    assert_eq!(impl_waiter["bypass_count"], 1, "{impl_waiter}");
}

/// Claim: waiting processes wake up promptly via OS events when the holder
/// releases without fixed sleep-polling loops, emitting flushed progress lines.
#[test]
fn event_driven_wakeup_admits_waiter_promptly_on_release() {
    let name = lock_name();
    let holder_repo = Repo::new();
    let waiter_repo = Repo::new();
    let holder_ready_path = holder_repo.home.join("holder-ready");
    let holder_release_path = holder_repo.home.join("holder-release");
    let waiter_entered_path = holder_repo.home.join("waiter-entered");
    let mut holder_ready = Signal::new(&holder_ready_path);
    let mut holder_release = Signal::new(&holder_release_path);
    let mut waiter_entered = Signal::new(&waiter_entered_path);
    let script = holder_repo.home.join("wakeup.py");
    fs::write(
        &script,
        format!(
            r#"import sys
if sys.argv[1] == 'holder':
    with open({holder_ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({holder_release_path:?}, 'rb', buffering=0) as f: f.read(1)
else:
    with open({waiter_entered_path:?}, 'wb', buffering=0) as f: f.write(b'x')
"#
        ),
    )
    .unwrap();
    declare(
        &holder_repo,
        &format!("python3 {} holder", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    declare(
        &waiter_repo,
        &format!("python3 {} waiter", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    begin(&holder_repo, "holder");
    begin(&waiter_repo, "waiter");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    holder_ready.wait();

    let mut two = shared_spawn(
        &waiter_repo,
        &holder_repo.home,
        &["verify", "--gate", "unit"],
    );
    let (rx2, handle2) = spawn_stderr_channel(&mut two);
    recv_line_matching(
        &rx2,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "waiter entering queue",
    );

    let released_at = Instant::now();
    holder_release.send();
    waiter_entered.wait();
    let wakeup_elapsed = released_at.elapsed();
    assert!(
        wakeup_elapsed < Duration::from_secs(2),
        "event-driven wakeup took too long: {wakeup_elapsed:?}"
    );

    let one_out = one.wait_with_output().unwrap();
    let two_out = two.wait_with_output().unwrap();
    let stderr2 = handle2.join().unwrap();
    assert!(
        one_out.status.success(),
        "{}",
        String::from_utf8_lossy(&one_out.stderr)
    );
    assert!(two_out.status.success(), "{stderr2}");
    assert!(stderr2.contains("admitted after "), "{stderr2}");
    eprintln!(
        "event-driven wakeup latency: {}ms",
        wakeup_elapsed.as_millis()
    );
}

/// Claim: killing a queued waiter cleanly recovers its queue slot via OS
/// close notification and advances waiters behind it without wedging the queue.
#[test]
fn interrupted_waiter_is_recovered_and_queue_advances() {
    let name = lock_name();
    let holder_repo = Repo::new();
    let waiter1_repo = Repo::new();
    let waiter2_repo = Repo::new();
    let ready_path = holder_repo.home.join("ready");
    let release_path = holder_repo.home.join("release");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);
    let script = holder_repo.home.join("recover.py");
    fs::write(
        &script,
        format!(
            r#"import sys
if sys.argv[1] == 'holder':
    with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    declare(
        &holder_repo,
        &format!("python3 {} holder", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    declare(
        &waiter1_repo,
        &format!("python3 {} w1", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    declare(
        &waiter2_repo,
        &format!("python3 {} w2", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    begin(&holder_repo, "holder");
    begin(&waiter1_repo, "w1");
    begin(&waiter2_repo, "w2");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();

    let mut w1 = shared_spawn(
        &waiter1_repo,
        &holder_repo.home,
        &["verify", "--gate", "unit"],
    );
    let (rx1, handle1) = spawn_stderr_channel(&mut w1);
    recv_line_matching(
        &rx1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "w1 position 1",
    );

    let mut w2 = shared_spawn(
        &waiter2_repo,
        &holder_repo.home,
        &["verify", "--gate", "unit"],
    );
    let (rx2, handle2) = spawn_stderr_channel(&mut w2);
    recv_line_matching(
        &rx2,
        |line| line.contains("waiting for exclusive") && line.contains("position 2"),
        "w2 position 2",
    );

    let before_kill = json_stdout(holder_repo.arc(&holder_repo.root).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    let waiters_before = before_kill["locks"][0]["waiters"].as_array().unwrap();
    assert_eq!(waiters_before.len(), 2, "{before_kill}");
    let w1_req_id = waiters_before[0]["request_id"].as_str().unwrap().to_owned();
    let w2_req_id = waiters_before[1]["request_id"].as_str().unwrap().to_owned();

    // Hard-kill waiter 1 while the holder STILL holds the lock.
    w1.kill().unwrap();
    w1.wait().unwrap();
    let _ = handle1.join().unwrap();

    // Waiter 2 must wake via inotify and advance to position 1 while holder still holds.
    let promoted = recv_line_matching(
        &rx2,
        |line| line.contains("position 1, deadline "),
        "w2 promotion to position 1 after w1 SIGKILL",
    );
    assert!(promoted.contains(&w2_req_id), "{promoted}");

    let mid = json_stdout(holder_repo.arc(&holder_repo.root).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    let mid_lock = &mid["locks"][0];
    let mid_waiters = mid_lock["waiters"].as_array().unwrap();
    assert_eq!(mid_waiters.len(), 1, "{mid_lock}");
    assert_eq!(mid_waiters[0]["request_id"], w2_req_id, "{mid_lock}");
    assert_eq!(mid_waiters[0]["position"], 1, "{mid_lock}");
    let recovered = mid_lock["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["request_id"] == w1_req_id)
        .expect("killed waiter should be recorded in recent receipts");
    assert_eq!(recovered["state"], "cancelled", "{recovered}");
    assert_eq!(recovered["reason"], "interrupted-waiter", "{recovered}");
    assert!(recovered["finished_at"].as_str().is_some(), "{recovered}");

    // Release holder and verify waiter 2 succeeds cleanly.
    release.send();
    let one_out = one.wait_with_output().unwrap();
    let w2_out = w2.wait_with_output().unwrap();
    let stderr2 = handle2.join().unwrap();
    assert!(
        one_out.status.success(),
        "{}",
        String::from_utf8_lossy(&one_out.stderr)
    );
    assert!(w2_out.status.success(), "{stderr2}");
}

/// Claim: admission expiry starts no command, records a durable `expired`
/// receipt with exit code 75 (`EX_TEMPFAIL`), records `not-admitted` with exact
/// `wait_ms` and `admission_ms`, and leaves the execution timeout completely
/// untouched (both on expiry and after waiting before admission).
#[test]
fn admission_expiry_records_durable_receipt_and_leaves_execution_timeout_untouched() {
    // Part 1: admission expiry leaves command unrun and execution timeout untouched.
    let name = lock_name();
    let repo = Repo::new();
    declare(
        &repo,
        "touch never-ran",
        &format!("exclusive={name:?}\nadmission='200ms'\ntimeout='5s'\n"),
    );
    begin(&repo, "expired-receipt");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(&repo, &name))
        .unwrap();
    // SAFETY: the fixture owns this descriptor.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);

    let output = repo
        .arc(&repo.root)
        .args(["verify", "--gate", "unit"])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not-admitted after "), "{stderr}");
    assert!(stderr.contains("(exit 75)"), "{stderr}");
    assert!(!repo.root.join("never-ran").exists());

    let receipt = evidence(&repo, "expired-receipt");
    assert_eq!(receipt["result"], "not-admitted", "{receipt}");
    assert_eq!(receipt["timed_out"], false, "{receipt}");
    assert!(receipt["run_ms"].is_null(), "{receipt}");
    assert!(receipt["wait_ms"].as_u64().unwrap() >= 180, "{receipt}");
    assert_eq!(receipt["admission_ms"], 200, "{receipt}");
    assert_eq!(receipt["execution_limit_ms"], 5000, "{receipt}");
    assert_eq!(receipt["execution_limit_origin"], "timeout", "{receipt}");

    let admission = json_stdout(
        repo.arc(&repo.root)
            .args(["gates", "admission", &name, "--json"]),
    );
    let recent = admission["locks"][0]["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 1, "{admission}");
    assert_eq!(recent[0]["state"], "expired", "{recent:?}");
    assert_eq!(recent[0]["exit_code"], 75, "{recent:?}");
    assert_eq!(recent[0]["reason"], "admission-expired", "{recent:?}");
    assert_eq!(recent[0]["admission_ms"], 200, "{recent:?}");
    assert!(
        recent[0]["waited_ms"].as_u64().unwrap() >= 180,
        "{recent:?}"
    );
    assert!(recent[0]["admitted_at"].is_null(), "{recent:?}");
    assert!(recent[0]["finished_at"].as_str().is_some(), "{recent:?}");
    drop(lock);

    // Part 2: waiting in queue does NOT eat into the execution timeout after admission.
    let name2 = lock_name();
    let holder_repo = Repo::new();
    let waiter_repo = Repo::new();
    let ready_path = holder_repo.home.join("ready");
    let release_path = holder_repo.home.join("release");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);
    let holder_script = holder_repo.home.join("hold.py");
    fs::write(
        &holder_script,
        format!(
            r#"with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    declare(
        &holder_repo,
        &format!("python3 {}", holder_script.display()),
        &format!("exclusive={name2:?}\nadmission='5s'\n"),
    );
    declare(
        &waiter_repo,
        "python3 -c 'import time; time.sleep(0.45)'",
        &format!("exclusive={name2:?}\nadmission='5s'\ntimeout='1s'\n"),
    );
    begin(&holder_repo, "holder");
    begin(&waiter_repo, "waited-timeout");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();
    let mut two = shared_spawn(
        &waiter_repo,
        &holder_repo.home,
        &["verify", "--gate", "unit"],
    );
    let (rx2, handle2) = spawn_stderr_channel(&mut two);
    recv_line_matching(
        &rx2,
        |line| line.contains("waiting for exclusive"),
        "waiter entering queue for timeout check",
    );
    // Hold for 700ms so wait (700ms) + run (450ms) = 1150ms > 1000ms execution timeout.
    elapsed_event(Duration::from_millis(700));
    release.send();
    let one_out = one.wait_with_output().unwrap();
    let two_out = two.wait_with_output().unwrap();
    let stderr2 = handle2.join().unwrap();
    assert!(one_out.status.success());
    assert!(
        two_out.status.success(),
        "queue wait consumed execution timeout: {stderr2}\n{}",
        evidence(&waiter_repo, "waited-timeout")
    );
    let receipt2 = evidence(&waiter_repo, "waited-timeout");
    assert_eq!(receipt2["result"], "pass", "{receipt2}");
    assert_eq!(receipt2["timed_out"], false, "{receipt2}");
    assert!(receipt2["wait_ms"].as_u64().unwrap() >= 650, "{receipt2}");
    assert!(receipt2["run_ms"].as_u64().unwrap() >= 400, "{receipt2}");
    assert_eq!(receipt2["execution_limit_ms"], 1000, "{receipt2}");
}

/// Claim: exclusion never breaks under concurrent processes contending on one
/// exclusive lock, and every request receives a unique monotonic arrival sequence
/// and durable `finished` receipt.
#[test]
fn exclusive_never_breaks_under_concurrent_processes() {
    let name = lock_name();
    let repos: Vec<Repo> = (0..4).map(|_| Repo::new()).collect();
    let shared_home = repos[0].home.clone();
    let marker = shared_home.join("active-marker");
    let log_file = shared_home.join("completed.log");
    let script = shared_home.join("stress.py");
    fs::write(
        &script,
        format!(
            r#"import os, sys, time
marker = {marker:?}
fd = os.open(marker, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
os.close(fd)
time.sleep(0.04)
with open({log_file:?}, 'a') as f:
    f.write(sys.argv[1] + '\n')
os.unlink(marker)
"#
        ),
    )
    .unwrap();

    for (idx, repo) in repos.iter().enumerate() {
        declare(
            repo,
            &format!("python3 {} worker-{idx}", script.display()),
            &format!("exclusive={name:?}\nadmission='30s'\n"),
        );
        begin(repo, &format!("worker-{idx}"));
    }

    let children: Vec<Child> = repos
        .iter()
        .map(|repo| shared_spawn(repo, &shared_home, &["verify", "--gate", "unit"]))
        .collect();
    for (idx, child) in children.into_iter().enumerate() {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "worker {idx} failed (possible exclusion violation): {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert!(!marker.exists(), "marker left behind");
    let completed = fs::read_to_string(&log_file).unwrap();
    assert_eq!(completed.lines().count(), 4, "{completed}");

    let view =
        json_stdout(
            repos[0]
                .arc(&repos[0].root)
                .args(["gates", "admission", &name, "--json"]),
        );
    let lock = &view["locks"][0];
    assert_eq!(lock["held"], false, "{lock}");
    assert!(lock["waiters"].as_array().unwrap().is_empty(), "{lock}");
    let recent = lock["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 4, "{lock}");
    let mut seqs: Vec<u64> = recent
        .iter()
        .map(|item| {
            assert_eq!(item["state"], "finished", "{item}");
            item["arrival_seq"].as_u64().unwrap()
        })
        .collect();
    seqs.sort();
    assert_eq!(seqs, vec![1, 2, 3, 4], "{recent:?}");
    let unique_ids: std::collections::BTreeSet<&str> = recent
        .iter()
        .map(|item| item["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(unique_ids.len(), 4, "{recent:?}");
}

fn register_acceptance_candidate(repo: &Repo, change_name: &str, candidate_id: &str) {
    begin(repo, change_name);
    repo.arc(&repo.root)
        .args(["brief", change_name, "--body-file", "-"])
        .write_stdin("Exercise exclusive acceptance admission.")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "candidate",
            "register",
            "--tree",
            "HEAD",
            "--brief",
            change_name,
            "--producer",
            "fixture",
            "--id",
            candidate_id,
        ])
        .assert()
        .success();
}

/// Claim: across projects sharing one exclusive lock, admission prefers
/// `landing > acceptance > implementation` (FIFO within each role) and enforces
/// the two-turn anti-starvation bound so a stream of landing requests cannot
/// starve an older implementation waiter, while preserving airtight mutual
/// exclusion and projected scheduled positions.
#[test]
fn priority_ordering_and_two_turn_anti_starvation_across_projects() {
    let name = lock_name();
    let holder_repo = Repo::new();
    let i1_repo = Repo::new();
    let a1_repo = Repo::new();
    let l1_repo = Repo::new();
    let l2_repo = Repo::new();
    let l3_repo = Repo::new();
    let shared_home = holder_repo.home.clone();

    let ready_path = shared_home.join("ready");
    let release_path = shared_home.join("release");
    let marker = shared_home.join("active-marker");
    let order_log = shared_home.join("order.log");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);

    let script = shared_home.join("fair-gate.py");
    fs::write(
        &script,
        format!(
            r#"import os, sys, time
marker = {marker:?}
fd = os.open(marker, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
os.close(fd)
tag = sys.argv[1]
with open({order_log:?}, 'a') as f:
    f.write(tag + '\n')
    f.flush()
if tag == 'holder':
    with open({ready_path:?}, 'wb', buffering=0) as f:
        f.write(b'x')
    with open({release_path:?}, 'rb', buffering=0) as f:
        f.read(1)
else:
    time.sleep(0.03)
os.unlink(marker)
"#
        ),
    )
    .unwrap();

    let extra = format!("exclusive={name:?}\nadmission='30s'\n");
    for (repo, tag) in [
        (&holder_repo, "holder"),
        (&i1_repo, "i1"),
        (&a1_repo, "a1"),
        (&l1_repo, "l1"),
        (&l2_repo, "l2"),
        (&l3_repo, "l3"),
    ] {
        declare(repo, &format!("python3 {} {tag}", script.display()), &extra);
    }
    begin(&holder_repo, "holder");
    begin(&i1_repo, "i1");
    register_acceptance_candidate(&a1_repo, "a1", "cand-a1");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();

    // Enqueue i1 (implementation, seq 2), then a1 (acceptance, seq 3), then
    // l1, l2, l3 (landing, seq 4, 5, 6). Wait for each initial queue line so
    // arrival_seq ordering is deterministic before releasing the holder.
    let mut w_i1 = shared_spawn(&i1_repo, &shared_home, &["verify", "--gate", "unit"]);
    let (rx_i1, h_i1) = spawn_stderr_channel(&mut w_i1);
    recv_line_matching(
        &rx_i1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "i1 initial position 1",
    );

    let mut w_a1 = shared_spawn(&a1_repo, &shared_home, &["candidate", "verify", "cand-a1"]);
    let (rx_a1, h_a1) = spawn_stderr_channel(&mut w_a1);
    recv_line_matching(
        &rx_a1,
        |line| line.contains("waiting for exclusive") && line.contains("role acceptance"),
        "a1 initial queue entry",
    );

    let mut w_l1 = shared_spawn(
        &l1_repo,
        &shared_home,
        &["publication", "--target", "master"],
    );
    let (rx_l1, h_l1) = spawn_stderr_channel(&mut w_l1);
    recv_line_matching(
        &rx_l1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "l1 jumps to position 1",
    );

    let mut w_l2 = shared_spawn(
        &l2_repo,
        &shared_home,
        &["publication", "--target", "master"],
    );
    let (rx_l2, h_l2) = spawn_stderr_channel(&mut w_l2);
    recv_line_matching(
        &rx_l2,
        |line| line.contains("waiting for exclusive") && line.contains("position 2"),
        "l2 takes position 2",
    );

    let mut w_l3 = shared_spawn(
        &l3_repo,
        &shared_home,
        &["publication", "--target", "master"],
    );
    let (rx_l3, h_l3) = spawn_stderr_channel(&mut w_l3);
    recv_line_matching(
        &rx_l3,
        |line| line.contains("waiting for exclusive") && line.contains("position 4"),
        "l3 scheduled behind i1 anti-starvation turn at position 4",
    );

    // Inspect projected queue order before releasing holder:
    // #1 l1 (landing, seq 4) -> bypass 1
    // #2 l2 (landing, seq 5) -> bypass 2
    // #3 i1 (implementation, seq 2) -> anti-starvation turn (resets bypass to 0)
    // #4 l3 (landing, seq 6) -> bypass 1 over a1
    // #5 a1 (acceptance, seq 3) -> oldest remaining
    let pre = json_stdout(holder_repo.arc(&holder_repo.root).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    let pre_waiters = pre["locks"][0]["waiters"].as_array().unwrap();
    assert_eq!(pre_waiters.len(), 5, "{pre}");
    let pre_plan: Vec<(u64, &str, u64)> = pre_waiters
        .iter()
        .map(|w| {
            (
                w["position"].as_u64().unwrap(),
                w["role"].as_str().unwrap(),
                w["arrival_seq"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        pre_plan,
        vec![
            (1, "landing", 4),
            (2, "landing", 5),
            (3, "implementation", 2),
            (4, "landing", 6),
            (5, "acceptance", 3),
        ],
        "projected schedule must honor priority + two-turn anti-starvation: {pre}"
    );

    // Release holder and let all 5 waiters drain across simultaneous wakeups.
    release.send();
    let one_out = one.wait_with_output().unwrap();
    let i1_out = w_i1.wait_with_output().unwrap();
    let a1_out = w_a1.wait_with_output().unwrap();
    let l1_out = w_l1.wait_with_output().unwrap();
    let l2_out = w_l2.wait_with_output().unwrap();
    let l3_out = w_l3.wait_with_output().unwrap();
    let s_i1 = h_i1.join().unwrap();
    let s_a1 = h_a1.join().unwrap();
    let s_l1 = h_l1.join().unwrap();
    let s_l2 = h_l2.join().unwrap();
    let s_l3 = h_l3.join().unwrap();

    assert!(one_out.status.success());
    assert!(i1_out.status.success(), "{s_i1}");
    assert!(a1_out.status.success(), "{s_a1}");
    assert!(l1_out.status.success(), "{s_l1}");
    assert!(l2_out.status.success(), "{s_l2}");
    assert!(l3_out.status.success(), "{s_l3}");
    assert!(!marker.exists(), "exclusion marker leaked");

    let actual_order: Vec<String> = fs::read_to_string(&order_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        actual_order,
        vec!["holder", "l1", "l2", "i1", "l3", "a1"],
        "actual admission order must match priority + two-turn anti-starvation"
    );

    let post = json_stdout(holder_repo.arc(&holder_repo.root).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    let post_lock = &post["locks"][0];
    assert_eq!(post_lock["held"], false, "{post_lock}");
    assert_eq!(
        post_lock["fairness"]["consecutive_priority_bypasses"], 0,
        "{post_lock}"
    );
    assert_eq!(
        post_lock["fairness"]["max_priority_bypasses"], 2,
        "{post_lock}"
    );
    assert_eq!(
        post_lock["fairness"]["total_priority_bypasses"], 3,
        "{post_lock}"
    );
    assert_eq!(
        post_lock["fairness"]["total_anti_starvation_grants"], 1,
        "{post_lock}"
    );

    let recent = post_lock["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 6, "{post_lock}");
    let i1_receipt = recent.iter().find(|r| r["arrival_seq"] == 2).unwrap();
    assert_eq!(i1_receipt["bypass_count"], 2, "{i1_receipt}");
    assert_eq!(i1_receipt["anti_starvation"], true, "{i1_receipt}");
    let a1_receipt = recent.iter().find(|r| r["arrival_seq"] == 3).unwrap();
    assert_eq!(a1_receipt["bypass_count"], 3, "{a1_receipt}");
    for seq in [4u64, 5, 6] {
        let land_receipt = recent.iter().find(|r| r["arrival_seq"] == seq).unwrap();
        assert_eq!(land_receipt["priority_bypass"], true, "{land_receipt}");
    }
}

/// Claim: killing a higher-priority waiter advances remaining waiters without
/// stalling or corrupting fairness state, and a stale `admitted` receipt plus
/// simultaneous mixed-role contention on one slot preserves exclusion and clean
/// recovery.
#[test]
fn disappearing_priority_waiter_and_stale_owner_preserve_fairness_and_exclusion() {
    // Part 1: hard-killing a position-1 landing waiter promotes the next landing
    // waiter and keeps the older implementation waiter's schedule intact.
    let name = lock_name();
    let holder_repo = Repo::new();
    let i1_repo = Repo::new();
    let l1_repo = Repo::new();
    let l2_repo = Repo::new();
    let shared_home = holder_repo.home.clone();
    let ready_path = shared_home.join("ready-p1");
    let release_path = shared_home.join("release-p1");
    let order_log = shared_home.join("order-p1.log");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);

    let script = shared_home.join("p1.py");
    fs::write(
        &script,
        format!(
            r#"import sys
tag = sys.argv[1]
with open({order_log:?}, 'a') as f:
    f.write(tag + '\n')
    f.flush()
if tag == 'holder':
    with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    let extra = format!("exclusive={name:?}\nadmission='30s'\n");
    for (repo, tag) in [
        (&holder_repo, "holder"),
        (&i1_repo, "i1"),
        (&l1_repo, "l1"),
        (&l2_repo, "l2"),
    ] {
        declare(repo, &format!("python3 {} {tag}", script.display()), &extra);
    }
    begin(&holder_repo, "holder");
    begin(&i1_repo, "i1");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();

    let mut w_i1 = shared_spawn(&i1_repo, &shared_home, &["verify", "--gate", "unit"]);
    let (rx_i1, h_i1) = spawn_stderr_channel(&mut w_i1);
    recv_line_matching(
        &rx_i1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "i1 initial pos 1",
    );

    let mut w_l1 = shared_spawn(
        &l1_repo,
        &shared_home,
        &["publication", "--target", "master"],
    );
    let (rx_l1, h_l1) = spawn_stderr_channel(&mut w_l1);
    recv_line_matching(
        &rx_l1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "l1 jumps to pos 1",
    );

    let mut w_l2 = shared_spawn(
        &l2_repo,
        &shared_home,
        &["publication", "--target", "master"],
    );
    let (rx_l2, h_l2) = spawn_stderr_channel(&mut w_l2);
    recv_line_matching(
        &rx_l2,
        |line| line.contains("waiting for exclusive") && line.contains("position 2"),
        "l2 takes pos 2",
    );

    // Hard-kill position-1 landing waiter l1 while holder still holds the lock.
    w_l1.kill().unwrap();
    w_l1.wait().unwrap();
    let _ = h_l1.join().unwrap();

    recv_line_matching(
        &rx_l2,
        |line| line.contains("position 1, deadline "),
        "l2 promoted to pos 1 after l1 killed",
    );

    release.send();
    assert!(one.wait_with_output().unwrap().status.success());
    let l2_out = w_l2.wait_with_output().unwrap();
    let i1_out = w_i1.wait_with_output().unwrap();
    let s_l2 = h_l2.join().unwrap();
    let s_i1 = h_i1.join().unwrap();
    assert!(l2_out.status.success(), "{s_l2}");
    assert!(i1_out.status.success(), "{s_i1}");

    let order: Vec<String> = fs::read_to_string(&order_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(order, vec!["holder", "l2", "i1"]);

    // Part 2: stale admitted owner + stale fairness file + simultaneous mixed-role launch.
    let name2 = lock_name();
    let r_land = Repo::new();
    let r_acc = Repo::new();
    let r_imp1 = Repo::new();
    let r_imp2 = Repo::new();
    let home2 = r_land.home.clone();
    let key2 = hex::encode(Sha256::digest(name2.as_bytes()));
    let state_dir2 = home2.join(format!(".local/ai/arc/exclusive/{key2}.d"));
    fs::create_dir_all(state_dir2.join("receipts")).unwrap();
    fs::create_dir_all(state_dir2.join("waiters")).unwrap();
    fs::write(state_dir2.join("name"), name2.as_bytes()).unwrap();
    fs::write(state_dir2.join("seq"), b"1").unwrap();
    fs::write(
        state_dir2.join("fairness.json"),
        r#"{"consecutive_priority_bypasses":2,"max_priority_bypasses":2,"last_bypass_arrival_seq":1,"total_priority_bypasses":2,"total_anti_starvation_grants":0}"#,
    )
    .unwrap();
    fs::write(
        state_dir2.join("receipts/adm-stale-owner.json"),
        serde_json::json!({
            "schema": "arc-exclusive-admission/1",
            "request_id": "adm-stale-owner",
            "name": name2,
            "role": "landing",
            "arrival_seq": 1,
            "arrival_ns": 1,
            "arrived_at": "2026-01-01T00:00:00.000Z",
            "owner": {
                "pid": 999999,
                "project": "/tmp/stale",
                "change": "stale",
                "gate": "unit"
            },
            "state": "admitted",
            "position": 0,
            "admission_ms": 5000,
            "deadline_at": "2026-01-01T00:00:05.000Z",
            "waited_ms": 0,
            "admitted_at": "2026-01-01T00:00:00.000Z"
        })
        .to_string(),
    )
    .unwrap();

    let marker2 = home2.join("active-p2");
    let log2 = home2.join("done-p2.log");
    let script2 = home2.join("p2.py");
    fs::write(
        &script2,
        format!(
            r#"import os, sys, time
marker = {marker2:?}
fd = os.open(marker, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
os.close(fd)
time.sleep(0.03)
with open({log2:?}, 'a') as f:
    f.write(sys.argv[1] + '\n')
os.unlink(marker)
"#
        ),
    )
    .unwrap();
    let extra2 = format!("exclusive={name2:?}\nadmission='30s'\n");
    for (repo, tag) in [
        (&r_land, "land"),
        (&r_acc, "acc"),
        (&r_imp1, "imp1"),
        (&r_imp2, "imp2"),
    ] {
        declare(
            repo,
            &format!("python3 {} {tag}", script2.display()),
            &extra2,
        );
    }
    register_acceptance_candidate(&r_acc, "acc", "cand-acc");
    begin(&r_imp1, "imp1");
    begin(&r_imp2, "imp2");

    // Launch all four mixed-role processes simultaneously against the stale-owner lock.
    let c_land = shared_spawn(&r_land, &home2, &["publication", "--target", "master"]);
    let c_acc = shared_spawn(&r_acc, &home2, &["candidate", "verify", "cand-acc"]);
    let c_imp1 = shared_spawn(&r_imp1, &home2, &["verify", "--gate", "unit"]);
    let c_imp2 = shared_spawn(&r_imp2, &home2, &["verify", "--gate", "unit"]);

    for (label, child) in [
        ("land", c_land),
        ("acc", c_acc),
        ("imp1", c_imp1),
        ("imp2", c_imp2),
    ] {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{label} failed under simultaneous mixed-role contention: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(!marker2.exists(), "marker leaked");
    assert_eq!(fs::read_to_string(&log2).unwrap().lines().count(), 4);

    let after2 =
        json_stdout(
            r_land
                .arc(&r_land.root)
                .args(["gates", "admission", &name2, "--json"]),
        );
    let lock2 = &after2["locks"][0];
    assert_eq!(lock2["held"], false, "{lock2}");
    assert_eq!(
        lock2["fairness"]["consecutive_priority_bypasses"], 0,
        "{lock2}"
    );
    let stale_after = lock2["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["request_id"] == "adm-stale-owner")
        .expect("stale owner should be finalized in recent");
    assert_eq!(stale_after["state"], "finished", "{stale_after}");
}

fn shared_spawn_env(repo: &Repo, home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Child {
    let mut command = Command::new(arc_binary());
    let fixture = repo.fixture_env(AssertCommand::new("true"), &repo.root);
    command
        .current_dir(&repo.root)
        .args(args)
        .envs(
            fixture
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .env("ARC_SANDBOX", home)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in fixture.get_envs() {
        if value.is_none() {
            command.env_remove(key);
        }
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.spawn().unwrap()
}

fn shared_arc(repo: &Repo, home: &Path) -> AssertCommand {
    let mut cmd = repo.arc(&repo.root);
    cmd.env("ARC_SANDBOX", home).env("HOME", home);
    cmd
}

fn wait_for_json_file(path: &Path) -> serde_json::Value {
    let deadline = Instant::now() + HANG_BOUND;
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                return value;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for JSON file {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_pid_file(path: &Path) -> u32 {
    let deadline = Instant::now() + HANG_BOUND;
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                return pid;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for PID file {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn proc_state(pid: u32) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?.1.chars().next()
}

fn wait_proc_dead(pid: u32) -> bool {
    let deadline = Instant::now() + HANG_BOUND;
    loop {
        if matches!(proc_state(pid), None | Some('Z' | 'X')) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn proc_start_ticks_for_test(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

fn verifications(repo: &Repo, name: &str) -> Vec<serde_json::Value> {
    let view = json_stdout(repo.arc(&repo.root).args(["show", name, "--json"]));
    view["verifications"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Claim: equivalent rebind preserves the original `arrival_seq` and queue place
/// when token, owner, resource, work fingerprint, and role all match; changing
/// work, owner, or priority/role (or passing a wrong token) is refused in strict
/// mode and requires fresh admission (new `arrival_seq`) in fresh mode.
#[test]
fn rebind_preserves_queue_place_for_equivalent_work_and_refuses_changed_work_owner_or_priority() {
    let name = lock_name();
    let holder_repo = Repo::new();
    let a_repo = Repo::new();
    let b_repo = Repo::new();
    let shared_home = holder_repo.home.clone();

    let ready_path = shared_home.join("rebind-ready");
    let release_path = shared_home.join("rebind-release");
    let order_log = shared_home.join("rebind-order.log");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);

    let script = shared_home.join("rebind-gate.py");
    fs::write(
        &script,
        format!(
            r#"import sys, time
tag = sys.argv[1]
with open({order_log:?}, 'a') as f:
    f.write(tag + '\n')
    f.flush()
if tag == 'holder':
    with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
else:
    time.sleep(0.03)
"#
        ),
    )
    .unwrap();

    let extra = format!("exclusive={name:?}\nadmission='30s'\n");
    declare(
        &holder_repo,
        &format!("python3 {} holder", script.display()),
        &extra,
    );
    // Repo A declares two gates sharing the same exclusive lock: `unit` (the work being rebound)
    // and `alt` (different gate/command/work) plus we also test changing priority via `publication`.
    a_repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand = {:?}\n{extra}\n[gates.alt]\ncommand = {:?}\n{extra}",
        format!("python3 {} a", script.display()),
        format!("python3 {} a-alt", script.display()),
    ));
    declare(&b_repo, &format!("python3 {} b", script.display()), &extra);
    begin(&holder_repo, "holder");
    begin(&a_repo, "chg-a");
    begin(&b_repo, "chg-b");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();

    // Waiter A1 arrives at seq 2 and records its private ownership ticket.
    let tok_a1_path = shared_home.join("tok-a1.json");
    let mut w_a1 = shared_spawn_env(
        &a_repo,
        &shared_home,
        &["verify", "--gate", "unit"],
        &[("ARC_ADMISSION_TOKEN_FILE", tok_a1_path.to_str().unwrap())],
    );
    let (rx_a1, h_a1) = spawn_stderr_channel(&mut w_a1);
    recv_line_matching(
        &rx_a1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "a1 position 1",
    );
    let tok_a1 = wait_for_json_file(&tok_a1_path);
    assert_eq!(tok_a1["arrival_seq"], 2, "{tok_a1}");
    let a1_id = tok_a1["request_id"].as_str().unwrap().to_owned();
    let a1_secret = tok_a1["ownership_token"].as_str().unwrap().to_owned();
    assert!(a1_secret.starts_with("tok-"), "{tok_a1}");

    // Waiter B arrives at seq 3 behind A1.
    let mut w_b = shared_spawn(&b_repo, &shared_home, &["verify", "--gate", "unit"]);
    let (rx_b, h_b) = spawn_stderr_channel(&mut w_b);
    recv_line_matching(
        &rx_b,
        |line| line.contains("waiting for exclusive") && line.contains("position 2"),
        "b position 2",
    );

    // Public `arc gates admission --json` MUST NOT expose the raw secret token.
    let pub_view = json_stdout(shared_arc(&a_repo, &shared_home).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    assert!(
        !pub_view.to_string().contains(&a1_secret),
        "public admission view leaked raw ownership_token!"
    );

    // Negative control 1: wrong token is refused and leaves A1 intact.
    let bad_tok_path = shared_home.join("bad-tok.json");
    fs::write(
        &bad_tok_path,
        serde_json::json!({
            "request_id": a1_id,
            "ownership_token": "tok-00000000000000000000000000000000",
        })
        .to_string(),
    )
    .unwrap();
    shared_arc(&a_repo, &shared_home)
        .env("ARC_ADMISSION_REBIND_FILE", &bad_tok_path)
        .args(["verify", "--gate", "unit"])
        .assert()
        .failure();

    // Negative control 2: different owner (project B) trying to steal A1's place is refused.
    shared_arc(&b_repo, &shared_home)
        .env("ARC_ADMISSION_REBIND_FILE", &tok_a1_path)
        .args(["verify", "--gate", "unit"])
        .assert()
        .failure();

    // Negative control 3: different gate / work (`alt` vs `unit`) is refused.
    shared_arc(&a_repo, &shared_home)
        .env("ARC_ADMISSION_REBIND_FILE", &tok_a1_path)
        .args(["verify", "--gate", "alt"])
        .assert()
        .failure();

    // Negative control 4: upgraded priority (`publication` = `landing` vs `implementation`) is refused.
    shared_arc(&a_repo, &shared_home)
        .env("ARC_ADMISSION_REBIND_FILE", &tok_a1_path)
        .args(["publication", "--target", "master"])
        .assert()
        .failure();

    // Negative control 5: changing gate command (work fingerprint) on the same gate/change/owner
    // is refused in strict mode, and in `fresh` mode allocates a fresh arrival_seq > 3 instead of
    // inheriting seq 2.
    a_repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand = {:?}\n{extra}\n[gates.alt]\ncommand = {:?}\n{extra}",
        format!("python3 {} a-changed-work", script.display()),
        format!("python3 {} a-alt", script.display()),
    ));
    let changed_err = shared_arc(&a_repo, &shared_home)
        .env("ARC_ADMISSION_REBIND_FILE", &tok_a1_path)
        .args(["verify", "--gate", "unit"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&changed_err.stderr).contains("work fingerprint changed"),
        "{}",
        String::from_utf8_lossy(&changed_err.stderr)
    );

    let tok_fresh_path = shared_home.join("tok-fresh.json");
    let mut w_fresh = shared_spawn_env(
        &a_repo,
        &shared_home,
        &["verify", "--gate", "unit"],
        &[
            ("ARC_ADMISSION_REBIND_FILE", tok_a1_path.to_str().unwrap()),
            ("ARC_ADMISSION_REBIND_MODE", "fresh"),
            ("ARC_ADMISSION_TOKEN_FILE", tok_fresh_path.to_str().unwrap()),
        ],
    );
    let (rx_fresh, h_fresh) = spawn_stderr_channel(&mut w_fresh);
    recv_line_matching(
        &rx_fresh,
        |line| line.contains("waiting for exclusive") && line.contains("position 3"),
        "changed work fresh admission placed at position 3 behind B",
    );
    let tok_fresh = wait_for_json_file(&tok_fresh_path);
    assert!(
        tok_fresh["arrival_seq"].as_u64().unwrap() > 3,
        "changed work stole old arrival_seq: {tok_fresh}"
    );
    // Cancel the extra fresh-admission waiter cleanly so the main queue stays clean.
    shared_arc(&a_repo, &shared_home)
        .args([
            "gates",
            "admission",
            "cancel",
            &name,
            tok_fresh["request_id"].as_str().unwrap(),
            "--token",
            tok_fresh["ownership_token"].as_str().unwrap(),
        ])
        .assert()
        .success();
    let fresh_out = w_fresh.wait_with_output().unwrap();
    let _ = h_fresh.join().unwrap();
    assert!(!fresh_out.status.success());

    // Restore original equivalent gate command on repo A, then rebind A1 -> A2!
    a_repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand = {:?}\n{extra}\n[gates.alt]\ncommand = {:?}\n{extra}",
        format!("python3 {} a", script.display()),
        format!("python3 {} a-alt", script.display()),
    ));
    let tok_a2_path = shared_home.join("tok-a2.json");
    let mut w_a2 = shared_spawn_env(
        &a_repo,
        &shared_home,
        &["verify", "--gate", "unit"],
        &[
            ("ARC_ADMISSION_REBIND_FILE", tok_a1_path.to_str().unwrap()),
            ("ARC_ADMISSION_TOKEN_FILE", tok_a2_path.to_str().unwrap()),
        ],
    );
    let (rx_a2, h_a2) = spawn_stderr_channel(&mut w_a2);
    recv_line_matching(
        &rx_a2,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "rebound a2 keeps position 1 ahead of b",
    );
    let tok_a2 = wait_for_json_file(&tok_a2_path);
    assert_eq!(
        tok_a2["arrival_seq"], 2,
        "equivalent rebind must preserve arrival_seq=2: {tok_a2}"
    );
    assert_ne!(tok_a2["request_id"], tok_a1["request_id"]);
    assert_ne!(tok_a2["ownership_token"], tok_a1["ownership_token"]);

    // Superseded waiter A1 wakes via inotify and exits non-zero without running or recording a pass.
    let a1_out = w_a1.wait_with_output().unwrap();
    let s_a1 = h_a1.join().unwrap();
    assert!(
        !a1_out.status.success(),
        "superseded A1 must not succeed: {s_a1}"
    );
    assert!(s_a1.contains("cancelled (rebound)"), "{s_a1}");

    let mid = json_stdout(shared_arc(&a_repo, &shared_home).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    let waiters = mid["locks"][0]["waiters"].as_array().unwrap();
    assert_eq!(waiters.len(), 2, "{mid}");
    assert_eq!(waiters[0]["request_id"], tok_a2["request_id"], "{mid}");
    assert_eq!(waiters[0]["arrival_seq"], 2, "{mid}");
    assert_eq!(waiters[0]["rebound_from"], a1_id, "{mid}");
    assert_eq!(waiters[0]["position"], 1, "{mid}");
    assert_eq!(waiters[1]["arrival_seq"], 3, "{mid}");
    assert_eq!(waiters[1]["position"], 2, "{mid}");

    // Release holder and prove A2 runs BEFORE B!
    release.send();
    assert!(one.wait_with_output().unwrap().status.success());
    let a2_out = w_a2.wait_with_output().unwrap();
    let b_out = w_b.wait_with_output().unwrap();
    let s_a2 = h_a2.join().unwrap();
    let s_b = h_b.join().unwrap();
    assert!(a2_out.status.success(), "{s_a2}");
    assert!(b_out.status.success(), "{s_b}");

    let order: Vec<String> = fs::read_to_string(&order_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        order,
        vec!["holder", "a", "b"],
        "equivalent rebind must preserve queue place ahead of later waiter B"
    );
}

/// Claim: cancelling an owned request during admission wait or right before
/// command launch transitions the receipt to `cancelled`, releases the waiter or
/// exclusive lock, advances queued waiters cleanly, never launches the command,
/// and never records a green verification receipt.
#[test]
fn cancel_before_launch_and_during_admission_wait_never_starts_command_or_records_pass() {
    // Part 1: Cancel during admission wait.
    let name = lock_name();
    let holder_repo = Repo::new();
    let w1_repo = Repo::new();
    let w2_repo = Repo::new();
    let shared_home = holder_repo.home.clone();
    let ready_path = shared_home.join("wait-ready");
    let release_path = shared_home.join("wait-release");
    let w1_ran = shared_home.join("w1-should-not-run");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);

    let script = shared_home.join("hold.py");
    fs::write(
        &script,
        format!(
            r#"with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    let extra = format!("exclusive={name:?}\nadmission='30s'\n");
    declare(
        &holder_repo,
        &format!("python3 {}", script.display()),
        &extra,
    );
    declare(&w1_repo, &format!("touch {}", w1_ran.display()), &extra);
    declare(&w2_repo, "true", &extra);
    begin(&holder_repo, "holder");
    begin(&w1_repo, "w1");
    begin(&w2_repo, "w2");

    let one = holder_repo.spawn_arc_piped(&holder_repo.root, &["verify", "--gate", "unit"]);
    ready.wait();

    let tok_w1_path = shared_home.join("tok-w1.json");
    let mut w1 = shared_spawn_env(
        &w1_repo,
        &shared_home,
        &["verify", "--gate", "unit"],
        &[("ARC_ADMISSION_TOKEN_FILE", tok_w1_path.to_str().unwrap())],
    );
    let (rx1, h1) = spawn_stderr_channel(&mut w1);
    recv_line_matching(
        &rx1,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "w1 enters queue at position 1",
    );
    let tok_w1 = wait_for_json_file(&tok_w1_path);

    let mut w2 = shared_spawn(&w2_repo, &shared_home, &["verify", "--gate", "unit"]);
    let (rx2, h2) = spawn_stderr_channel(&mut w2);
    recv_line_matching(
        &rx2,
        |line| line.contains("waiting for exclusive") && line.contains("position 2"),
        "w2 enters queue at position 2",
    );

    let cancel_json = json_stdout(shared_arc(&w1_repo, &shared_home).args([
        "gates",
        "admission",
        "cancel",
        &name,
        tok_w1["request_id"].as_str().unwrap(),
        "--token",
        tok_w1["ownership_token"].as_str().unwrap(),
        "--reason",
        "superseded-head",
        "--json",
    ]));
    assert_eq!(
        cancel_json["schema"], "arc-gate-admission/1",
        "{cancel_json}"
    );
    assert_eq!(cancel_json["outcome"], "cancelled", "{cancel_json}");
    assert_eq!(cancel_json["state"], "cancelled", "{cancel_json}");

    // W1 exits non-zero, never launches its command, and records ZERO pass receipts.
    let w1_out = w1.wait_with_output().unwrap();
    let s1 = h1.join().unwrap();
    assert!(!w1_out.status.success(), "cancelled waiter succeeded: {s1}");
    assert!(!w1_ran.exists(), "cancelled waiter launched its command!");
    assert!(
        verifications(&w1_repo, "w1").is_empty(),
        "cancelled waiter recorded verification evidence: {:?}",
        verifications(&w1_repo, "w1")
    );

    // W2 promotes immediately to position 1 while holder still holds.
    recv_line_matching(
        &rx2,
        |line| line.contains("position 1, deadline "),
        "w2 promoted to position 1 after w1 cancel",
    );

    release.send();
    assert!(one.wait_with_output().unwrap().status.success());
    let w2_out = w2.wait_with_output().unwrap();
    let s2 = h2.join().unwrap();
    assert!(w2_out.status.success(), "{s2}");

    // Part 2: Cancel before launch (after admission, right before command spawn).
    #[cfg(debug_assertions)]
    {
        let name2 = lock_name();
        let pre_repo = Repo::new();
        let pre_ran = pre_repo.home.join("pre-launch-should-not-run");
        declare(
            &pre_repo,
            &format!("touch {}", pre_ran.display()),
            &format!("exclusive={name2:?}\nadmission='30s'\n"),
        );
        begin(&pre_repo, "pre-launch");
        let tok_pre_path = pre_repo.home.join("tok-pre.json");
        let mut pre = spawn_arc_at_rendezvous(
            &pre_repo,
            &pre_repo.root,
            &["verify", "--gate", "unit"],
            "gate-before-launch",
            &[("ARC_ADMISSION_TOKEN_FILE", tok_pre_path.to_str().unwrap())],
        );
        let tok_pre = wait_for_json_file(&tok_pre_path);
        let cancel_pre = json_stdout(pre_repo.arc(&pre_repo.root).args([
            "gates",
            "admission",
            "cancel",
            &name2,
            tok_pre["request_id"].as_str().unwrap(),
            "--token",
            tok_pre["ownership_token"].as_str().unwrap(),
            "--reason",
            "cancelled-before-launch",
            "--json",
        ]));
        assert_eq!(cancel_pre["outcome"], "cancelling", "{cancel_pre}");
        release_lock_wait(&mut pre);
        let pre_out = pre.wait_with_output().unwrap();
        assert!(
            !pre_out.status.success(),
            "cancel before launch must fail: {}",
            String::from_utf8_lossy(&pre_out.stderr)
        );
        assert!(
            !pre_ran.exists(),
            "command was spawned despite cancellation before launch!"
        );
        assert!(
            verifications(&pre_repo, "pre-launch").is_empty(),
            "cancel before launch recorded verification evidence"
        );
        let after = json_stdout(pre_repo.arc(&pre_repo.root).args([
            "gates",
            "admission",
            &name2,
            "--json",
        ]));
        assert_eq!(after["locks"][0]["held"], false, "{after}");
        assert_eq!(
            after["locks"][0]["recent"][0]["state"], "cancelled",
            "{after}"
        );
        // Lock is cleanly available to a subsequent run.
        pre_repo
            .arc(&pre_repo.root)
            .args(["verify", "--gate", "unit"])
            .assert()
            .success();
        assert!(pre_ran.exists());
    }
}

/// Claim: cancelling an actively running exclusive command kills ONLY its
/// verified owned process group while retaining the exclusive lock until the
/// last detached descendant exits, waking another project sharing the lock only
/// after that descendant exits, and never recording a green pass.
#[test]
fn cancel_after_spawn_kills_owned_group_and_keeps_lock_until_detached_descendant_exits() {
    let name = lock_name();
    let proj_a = Repo::new();
    let proj_b = Repo::new();
    let shared_home = proj_a.home.clone();

    let desc_ready_path = shared_home.join("desc-ready");
    let desc_release_path = shared_home.join("desc-release");
    let cmd_release_path = shared_home.join("cmd-release");
    let cmd_pid_path = shared_home.join("cmd.pid");
    let desc_pid_path = shared_home.join("desc.pid");
    let mut desc_ready = Signal::new(&desc_ready_path);
    let mut desc_release = Signal::new(&desc_release_path);
    let _cmd_release = Signal::new(&cmd_release_path);

    let script = shared_home.join("detached-runner.py");
    fs::write(
        &script,
        format!(
            r#"import os
if os.fork() == 0:
    os.setsid()
    with open({desc_pid_path:?}, 'w') as f:
        f.write(str(os.getpid()))
    os.closerange(0, 65536)
    with open({desc_ready_path:?}, 'wb', buffering=0) as f:
        f.write(b'x')
    with open({desc_release_path:?}, 'rb', buffering=0) as f:
        f.read(1)
    os._exit(0)
with open({cmd_pid_path:?}, 'w') as f:
    f.write(str(os.getpid()))
with open({cmd_release_path:?}, 'rb', buffering=0) as f:
    f.read(1)
"#
        ),
    )
    .unwrap();

    declare(
        &proj_a,
        &format!("python3 {}", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    declare(
        &proj_b,
        "true",
        &format!("exclusive={name:?}\nadmission='200ms'\n"),
    );
    begin(&proj_a, "proj-a");
    begin(&proj_b, "proj-b");

    let tok_a_path = shared_home.join("tok-a.json");
    let a_child = shared_spawn_env(
        &proj_a,
        &shared_home,
        &["verify", "--gate", "unit"],
        &[("ARC_ADMISSION_TOKEN_FILE", tok_a_path.to_str().unwrap())],
    );
    desc_ready.wait();
    let cmd_pid = wait_for_pid_file(&cmd_pid_path);
    let desc_pid = wait_for_pid_file(&desc_pid_path);
    let tok_a = wait_for_json_file(&tok_a_path);
    let a_req_id = tok_a["request_id"].as_str().unwrap().to_owned();
    let a_token = tok_a["ownership_token"].as_str().unwrap().to_owned();

    // Wait briefly until the parent has recorded `command_pgid` onto the durable receipt.
    let deadline = Instant::now() + HANG_BOUND;
    loop {
        let view = json_stdout(shared_arc(&proj_a, &shared_home).args([
            "gates",
            "admission",
            &name,
            "--json",
        ]));
        if view["locks"][0]["holder"]["holder_process"]["command_pgid"]
            .as_u64()
            .is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "command_pgid never recorded: {view}"
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Cross-project refusal: Project B cannot cancel Project A's lock even with wrong or real token!
    shared_arc(&proj_b, &shared_home)
        .args([
            "gates",
            "admission",
            "cancel",
            &name,
            &a_req_id,
            "--token",
            "tok-wrong",
        ])
        .assert()
        .failure();
    shared_arc(&proj_b, &shared_home)
        .args([
            "gates",
            "admission",
            "cancel",
            &name,
            &a_req_id,
            "--token",
            &a_token,
        ])
        .assert()
        .failure();

    // Project A cancels its own running request with its real token.
    let cancel_out = json_stdout(shared_arc(&proj_a, &shared_home).args([
        "gates",
        "admission",
        "cancel",
        &name,
        &a_req_id,
        "--token",
        &a_token,
        "--reason",
        "superseded-run",
        "--json",
    ]));
    assert_eq!(cancel_out["outcome"], "cancelling", "{cancel_out}");
    assert_eq!(cancel_out["held"], true, "{cancel_out}");
    assert!(
        cancel_out["signalled_pgid"].as_u64().is_some(),
        "cancel must signal the verified command process group: {cancel_out}"
    );

    // Command leader is killed, while the detached descendant stays alive and keeps the lock held!
    assert!(wait_proc_dead(cmd_pid), "command leader was not killed");
    assert!(
        !matches!(proc_state(desc_pid), None | Some('Z' | 'X')),
        "detached descendant should still be alive"
    );

    // Project A's `arc verify` exits non-zero and records NO green verification receipt.
    let a_out = a_child.wait_with_output().unwrap();
    assert!(
        !a_out.status.success(),
        "cancelled run must exit non-zero: {}",
        String::from_utf8_lossy(&a_out.stderr)
    );
    assert!(
        verifications(&proj_a, "proj-a").is_empty(),
        "cancelled run recorded verification evidence: {:?}",
        verifications(&proj_a, "proj-a")
    );

    // While detached descendant lives, lock stays HELD and Project B (200ms admission) CANNOT enter.
    let mid = json_stdout(shared_arc(&proj_a, &shared_home).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    assert_eq!(mid["locks"][0]["held"], true, "{mid}");
    assert_eq!(mid["locks"][0]["holder"]["request_id"], a_req_id, "{mid}");
    assert_eq!(mid["locks"][0]["holder"]["cancel_requested"], true, "{mid}");

    shared_arc(&proj_b, &shared_home)
        .args(["verify", "--gate", "unit"])
        .assert()
        .code(1);
    assert_eq!(evidence(&proj_b, "proj-b")["result"], "not-admitted");

    // Now start Project B with a generous admission window so it queues behind the draining descendant.
    declare(
        &proj_b,
        "true",
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    let mut b_waiter = shared_spawn(&proj_b, &shared_home, &["verify", "--gate", "unit"]);
    let (rx_b, h_b) = spawn_stderr_channel(&mut b_waiter);
    recv_line_matching(
        &rx_b,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "project B waiting while detached descendant holds lock",
    );

    // Release the detached descendant -> holder exits -> lock releases -> Project B wakes and passes!
    desc_release.send();
    assert!(wait_proc_dead(desc_pid), "detached descendant did not exit");
    let b_out = b_waiter.wait_with_output().unwrap();
    let s_b = h_b.join().unwrap();
    assert!(
        b_out.status.success(),
        "project B failed after drain: {s_b}"
    );
    assert_eq!(evidence(&proj_b, "proj-b")["result"], "pass");

    let final_view = json_stdout(shared_arc(&proj_a, &shared_home).args([
        "gates",
        "admission",
        &name,
        "--json",
    ]));
    assert_eq!(final_view["locks"][0]["held"], false, "{final_view}");
    let a_final = final_view["locks"][0]["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["request_id"] == a_req_id)
        .expect("cancelled holder must appear in recent receipts");
    assert_eq!(
        a_final["state"], "cancelled",
        "cancelled holder must finalize as cancelled, not finished: {a_final}"
    );
    assert_eq!(a_final["reason"], "superseded-run", "{a_final}");
}

/// Claim: wrong tokens, public token hashes, double cancellation against a live
/// successor, recycled PIDs, and lost callers (both waiting and running with
/// detached descendants) never reclaim live work, signal unrelated processes,
/// unlock another owner's resource, or wedge the queue.
#[test]
fn cancel_security_wrong_token_double_cancel_recycled_pid_and_lost_caller() {
    // Part 1: Wrong token, public hash, and double cancellation while successor holds lock.
    let name = lock_name();
    let r1 = Repo::new();
    let r2 = Repo::new();
    let shared_home = r1.home.clone();
    let r1_ready_path = shared_home.join("sec-r1-ready");
    let r2_ready_path = shared_home.join("sec-r2-ready");
    let r2_release_path = shared_home.join("sec-r2-release");
    let r1_block_path = shared_home.join("sec-r1-block");
    let mut r1_ready = Signal::new(&r1_ready_path);
    let mut r2_ready = Signal::new(&r2_ready_path);
    let mut r2_release = Signal::new(&r2_release_path);
    let _r1_block = Signal::new(&r1_block_path);

    let script = shared_home.join("sec.py");
    fs::write(
        &script,
        format!(
            r#"import sys
tag = sys.argv[1]
if tag == 'r1':
    with open({r1_ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({r1_block_path:?}, 'rb', buffering=0) as f: f.read(1)
else:
    with open({r2_ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({r2_release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    let extra = format!("exclusive={name:?}\nadmission='30s'\n");
    declare(&r1, &format!("python3 {} r1", script.display()), &extra);
    declare(&r2, &format!("python3 {} r2", script.display()), &extra);
    begin(&r1, "r1");
    begin(&r2, "r2");

    let tok_r1_path = shared_home.join("tok-r1.json");
    let c1 = shared_spawn_env(
        &r1,
        &shared_home,
        &["verify", "--gate", "unit"],
        &[("ARC_ADMISSION_TOKEN_FILE", tok_r1_path.to_str().unwrap())],
    );
    r1_ready.wait();
    let tok_r1 = wait_for_json_file(&tok_r1_path);
    let r1_id = tok_r1["request_id"].as_str().unwrap().to_owned();
    let r1_tok = tok_r1["ownership_token"].as_str().unwrap().to_owned();

    // Read public token hash from `arc gates admission --json`.
    let view =
        json_stdout(shared_arc(&r1, &shared_home).args(["gates", "admission", &name, "--json"]));
    let r1_hash = view["locks"][0]["holder"]["ownership_token_hash"]
        .as_str()
        .unwrap()
        .to_owned();

    // Both bogus token and public hash are refused, leaving r1 running untouched.
    for bad in ["tok-bogus", r1_hash.as_str()] {
        shared_arc(&r1, &shared_home)
            .args([
                "gates",
                "admission",
                "cancel",
                &name,
                &r1_id,
                "--token",
                bad,
            ])
            .assert()
            .failure();
    }

    // Queue r2 behind r1.
    let mut c2 = shared_spawn(&r2, &shared_home, &["verify", "--gate", "unit"]);
    let (rx2, h2) = spawn_stderr_channel(&mut c2);
    recv_line_matching(
        &rx2,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "r2 queued behind r1",
    );

    // Cancel r1 with --wait so r1 drains cleanly and r2 acquires the lock.
    let first_cancel = json_stdout(shared_arc(&r1, &shared_home).args([
        "gates",
        "admission",
        "cancel",
        &name,
        &r1_id,
        "--token",
        &r1_tok,
        "--wait",
        "--json",
    ]));
    assert_eq!(first_cancel["outcome"], "cancelled", "{first_cancel}");
    assert!(!c1.wait_with_output().unwrap().status.success());

    // Wait for successor r2 to actively hold the exclusive lock.
    r2_ready.wait();

    // Double cancellation on r1 while r2 holds the lock is idempotent and leaves r2 untouched!
    let second_cancel = json_stdout(shared_arc(&r1, &shared_home).args([
        "gates",
        "admission",
        "cancel",
        &name,
        &r1_id,
        "--token",
        &r1_tok,
        "--json",
    ]));
    assert_eq!(
        second_cancel["outcome"], "already-cancelled",
        "{second_cancel}"
    );
    assert_eq!(second_cancel["held"], true, "{second_cancel}");
    assert!(second_cancel["signalled_pgid"].is_null(), "{second_cancel}");

    let during_r2 =
        json_stdout(shared_arc(&r2, &shared_home).args(["gates", "admission", &name, "--json"]));
    assert_eq!(during_r2["locks"][0]["held"], true, "{during_r2}");
    assert_ne!(during_r2["locks"][0]["holder"]["request_id"], r1_id);
    assert!(during_r2["locks"][0]["holder"]["cancel_requested"].is_null());

    r2_release.send();
    let c2_out = c2.wait_with_output().unwrap();
    let s2 = h2.join().unwrap();
    assert!(
        c2_out.status.success(),
        "double cancel harmed successor r2: {s2}"
    );

    // Part 2: Recycled PID refused via CLI without killing unrelated canary process.
    let name_rec = lock_name();
    let rec_repo = Repo::new();
    let key_rec = hex::encode(Sha256::digest(name_rec.as_bytes()));
    let state_rec = rec_repo
        .home
        .join(format!(".local/ai/arc/exclusive/{key_rec}.d"));
    fs::create_dir_all(state_rec.join("receipts")).unwrap();
    fs::create_dir_all(state_rec.join("waiters")).unwrap();
    fs::create_dir_all(state_rec.join("cancels")).unwrap();
    fs::write(state_rec.join("name"), name_rec.as_bytes()).unwrap();
    let lock_rec = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(&rec_repo, &name_rec))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(lock_rec.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );

    let mut canary = Command::new("sleep")
        .arg("60")
        .process_group(0)
        .spawn()
        .unwrap();
    let canary_pid = canary.id();
    let canary_ticks = proc_start_ticks_for_test(canary_pid).unwrap();
    let rec_tok = "tok-recycled-pid-cli-test-secret";
    let rec_tok_hash = hex::encode(Sha256::digest(rec_tok.as_bytes()));
    let primary = fs::canonicalize(&rec_repo.root)
        .unwrap()
        .display()
        .to_string();
    fs::write(
        lock_path(&rec_repo, &name_rec),
        serde_json::json!({
            "request_id": "adm-recycled-cli",
            "name": name_rec,
            "role": "implementation",
            "pid": std::process::id(),
            "pid_start_ticks": proc_start_ticks_for_test(std::process::id()),
            "project": primary,
            "change": "rec",
            "gate": "unit",
            "started_ns": 1
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        state_rec.join("receipts/adm-recycled-cli.json"),
        serde_json::json!({
            "schema": "arc-exclusive-admission/1",
            "request_id": "adm-recycled-cli",
            "name": name_rec,
            "role": "implementation",
            "arrival_seq": 1,
            "arrival_ns": 1,
            "arrived_at": "2026-01-01T00:00:00.000Z",
            "owner": {
                "pid": std::process::id(),
                "pid_start_ticks": proc_start_ticks_for_test(std::process::id()),
                "project": primary,
                "change": "rec",
                "gate": "unit"
            },
            "state": "admitted",
            "position": 0,
            "admission_ms": 5000,
            "deadline_at": "2026-01-01T00:00:05.000Z",
            "waited_ms": 0,
            "admitted_at": "2026-01-01T00:00:00.000Z",
            "ownership_token_hash": rec_tok_hash,
            "holder_process": {
                "holder_pid": std::process::id(),
                "holder_start_ticks": proc_start_ticks_for_test(std::process::id()),
                "command_pgid": canary_pid,
                "command_start_ticks": canary_ticks.wrapping_add(1)
            }
        })
        .to_string(),
    )
    .unwrap();

    let rec_err = rec_repo
        .arc(&rec_repo.root)
        .args([
            "gates",
            "admission",
            "cancel",
            &name_rec,
            "adm-recycled-cli",
            "--token",
            rec_tok,
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&rec_err.stderr).contains("start ticks mismatch"),
        "{}",
        String::from_utf8_lossy(&rec_err.stderr)
    );
    assert!(
        canary.try_wait().unwrap().is_none(),
        "recycled PID cancellation killed unrelated canary!"
    );
    let _ = canary.kill();
    let _ = canary.wait();
    drop(lock_rec);

    // Part 3: Lost caller (running with detached descendant + lost waiter).
    let name_lost = lock_name();
    let lost_a = Repo::new();
    let lost_b = Repo::new();
    let lost_home = lost_a.home.clone();
    let ld_ready_path = lost_home.join("ld-ready");
    let ld_release_path = lost_home.join("ld-release");
    let ld_block_path = lost_home.join("ld-block");
    let mut ld_ready = Signal::new(&ld_ready_path);
    let mut ld_release = Signal::new(&ld_release_path);
    let _ld_block = Signal::new(&ld_block_path);

    let ld_script = lost_home.join("lost-desc.py");
    fs::write(
        &ld_script,
        format!(
            r#"import os
if os.fork() == 0:
    os.setsid()
    os.closerange(0, 65536)
    with open({ld_ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
    with open({ld_release_path:?}, 'rb', buffering=0) as f: f.read(1)
    os._exit(0)
with open({ld_block_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    let extra_lost = format!("exclusive={name_lost:?}\nadmission='30s'\n");
    declare(
        &lost_a,
        &format!("python3 {}", ld_script.display()),
        &extra_lost,
    );
    declare(&lost_b, "true", &extra_lost);
    begin(&lost_a, "lost-a");
    begin(&lost_b, "lost-b");

    let tok_lost_path = lost_home.join("tok-lost.json");
    let mut lost_child = shared_spawn_env(
        &lost_a,
        &lost_home,
        &["verify", "--gate", "unit"],
        &[("ARC_ADMISSION_TOKEN_FILE", tok_lost_path.to_str().unwrap())],
    );
    ld_ready.wait();
    let tok_lost = wait_for_json_file(&tok_lost_path);
    let lost_id = tok_lost["request_id"].as_str().unwrap().to_owned();
    let lost_tok = tok_lost["ownership_token"].as_str().unwrap().to_owned();

    // Kill the original requester `arc verify` process (lost caller!) while detached descendant lives.
    lost_child.kill().unwrap();
    lost_child.wait().unwrap();

    // Queue Project B behind the surviving detached descendant.
    let mut lost_b_waiter = shared_spawn(&lost_b, &lost_home, &["verify", "--gate", "unit"]);
    let (rx_lb, h_lb) = spawn_stderr_channel(&mut lost_b_waiter);
    recv_line_matching(
        &rx_lb,
        |line| line.contains("waiting for exclusive") && line.contains("position 1"),
        "lost-b queued while lost-a detached descendant holds lock",
    );

    // Calling cancel after caller died must NOT unlock live detached descendant prematurely!
    let lost_cancel = json_stdout(shared_arc(&lost_a, &lost_home).args([
        "gates",
        "admission",
        "cancel",
        &name_lost,
        &lost_id,
        "--token",
        &lost_tok,
        "--json",
    ]));
    assert_eq!(lost_cancel["outcome"], "cancelling", "{lost_cancel}");
    assert_eq!(lost_cancel["held"], true, "{lost_cancel}");

    // Release detached descendant -> lock releases cleanly -> Project B succeeds!
    ld_release.send();
    let lb_out = lost_b_waiter.wait_with_output().unwrap();
    let s_lb = h_lb.join().unwrap();
    assert!(lb_out.status.success(), "lost caller wedged queue: {s_lb}");

    let lost_after = json_stdout(shared_arc(&lost_a, &lost_home).args([
        "gates",
        "admission",
        &name_lost,
        "--json",
    ]));
    assert_eq!(lost_after["locks"][0]["held"], false, "{lost_after}");
    let lost_rec = lost_after["locks"][0]["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["request_id"] == lost_id)
        .unwrap();
    assert_eq!(lost_rec["state"], "cancelled", "{lost_rec}");
}

/// Claim: even if a running gate command catches signals or exits 0 right as
/// cancellation is recorded, `arc verify` must abort and never record a green
/// pass verification receipt.
#[test]
fn cancelled_run_never_records_green_receipt_even_if_command_exits_zero() {
    let name = lock_name();
    let repo = Repo::new();
    let ready_path = repo.home.join("trap-ready");
    let release_path = repo.home.join("trap-release");
    let mut ready = Signal::new(&ready_path);
    let mut release = Signal::new(&release_path);

    let script = repo.home.join("exit-zero.py");
    fs::write(
        &script,
        format!(
            r#"import signal
signal.signal(signal.SIGTERM, signal.SIG_IGN)
with open({ready_path:?}, 'wb', buffering=0) as f: f.write(b'x')
with open({release_path:?}, 'rb', buffering=0) as f: f.read(1)
"#
        ),
    )
    .unwrap();
    declare(
        &repo,
        &format!("python3 {}", script.display()),
        &format!("exclusive={name:?}\nadmission='30s'\n"),
    );
    begin(&repo, "no-green");

    let tok_path = repo.home.join("tok-no-green.json");
    let child = shared_spawn_env(
        &repo,
        &repo.home,
        &["verify", "--gate", "unit"],
        &[("ARC_ADMISSION_TOKEN_FILE", tok_path.to_str().unwrap())],
    );
    ready.wait();
    let tok = wait_for_json_file(&tok_path);

    let cancel = json_stdout(repo.arc(&repo.root).args([
        "gates",
        "admission",
        "cancel",
        &name,
        tok["request_id"].as_str().unwrap(),
        "--token",
        tok["ownership_token"].as_str().unwrap(),
        "--json",
    ]));
    assert!(
        matches!(cancel["outcome"].as_str(), Some("cancelling" | "cancelled")),
        "{cancel}"
    );
    // Even if release arrives concurrently, the cancelled run must NEVER record a green pass.
    let _ = release.0.write_all(b"x");
    let out = child.wait_with_output().unwrap();
    assert!(
        !out.status.success(),
        "cancelled command must never exit 0: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = verifications(&repo, "no-green");
    assert!(
        recorded.iter().all(|v| v["result"] != "pass"),
        "cancelled run recorded a green pass receipt: {recorded:?}"
    );
}
