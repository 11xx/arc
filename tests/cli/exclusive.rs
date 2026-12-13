use crate::common::*;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};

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
        |line| line.contains("waiting for exclusive") && line.contains("position 2"),
        "waiter2 position 2 announcement",
    );
    assert!(wait_line_3.contains("role landing"), "{wait_line_3}");
    assert!(wait_line_3.contains("deadline "), "{wait_line_3}");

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
    assert_eq!(waiters[0]["arrival_seq"], 2, "{waiters:?}");
    assert_eq!(waiters[0]["role"], "implementation", "{waiters:?}");
    assert!(
        waiters[0]["owner"]["change"]
            .as_str()
            .unwrap()
            .starts_with("waiter1-"),
        "{waiters:?}"
    );
    assert!(
        !waiters[0]["deadline_at"].as_str().unwrap().is_empty(),
        "{waiters:?}"
    );

    assert_eq!(waiters[1]["state"], "waiting", "{waiters:?}");
    assert_eq!(waiters[1]["position"], 2, "{waiters:?}");
    assert_eq!(waiters[1]["arrival_seq"], 3, "{waiters:?}");
    assert_eq!(waiters[1]["role"], "landing", "{waiters:?}");
    assert_eq!(waiters[1]["owner"]["change"], "publication", "{waiters:?}");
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

    // Release the holder and confirm all three complete cleanly in order.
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
    assert!(stderr2.contains("admitted after "), "{stderr2}");
    assert!(stderr3.contains("position 1, deadline "), "{stderr3}");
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
    let recent = after_lock["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 3, "{after_lock}");
    for item in recent {
        assert_eq!(item["state"], "finished", "{item}");
        assert!(item["admitted_at"].as_str().is_some(), "{item}");
        assert!(item["finished_at"].as_str().is_some(), "{item}");
    }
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
