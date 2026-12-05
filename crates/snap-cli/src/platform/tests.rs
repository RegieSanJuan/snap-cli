use super::*;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;

const TIMEOUT: Duration = Duration::from_secs(8);
const HELPER_LIFETIME: Duration = Duration::from_secs(20);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("snap-platform-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create fixture: {error}"),
            }
        }
    }

    fn command(&self, role: &str) -> Command {
        helper_command(&self.0, role)
    }

    fn read(&self, name: &str) -> String {
        let path = self.0.join(name);
        let mut value = String::new();
        assert!(
            wait_until(Instant::now() + TIMEOUT, || {
                match fs::read_to_string(&path) {
                    Ok(read) => {
                        value = read;
                        Ok(true)
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                }
            })
            .unwrap(),
            "missing {}",
            path.display()
        );
        value
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Guard(Child);

impl Guard {
    fn kill(&mut self, deadline: Instant) {
        self.0.kill().unwrap();
        assert!(wait_until(deadline, || Ok(self.0.try_wait()?.is_some())).unwrap());
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.try_wait();
    }
}

fn helper_command(path: &Path, role: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "platform::tests::helper",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("SNAP_TEST_ROLE", role)
    .env("SNAP_TEST_PATH", path);
    cmd
}

fn publish(path: &Path, name: &str, data: impl AsRef<[u8]>) {
    let staging = path.join(format!("{name}.tmp"));
    fs::write(&staging, data).unwrap();
    fs::rename(staging, path.join(name)).unwrap();
}

fn park() {
    thread::sleep(HELPER_LIFETIME);
}

fn drain(mut reader: impl Read + Send + 'static) -> Receiver<io::Result<String>> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut found = String::new();
        let result = reader.read_to_string(&mut found).map(|_| found);
        let _ = send.send(result);
    });
    receive
}

#[test]
fn helper() {
    let Ok(role) = std::env::var("SNAP_TEST_ROLE") else {
        return;
    };
    let path = PathBuf::from(std::env::var_os("SNAP_TEST_PATH").unwrap());
    match role.as_str() {
        "client" => {
            let cmd = helper_command(&path, "daemon");
            #[cfg(unix)]
            let cmd = {
                let mut cmd = cmd;
                // SAFETY: stderr is the caller's piped stderr and the returned
                // descriptor is intentionally inherited unless spawn marks it.
                let fd = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD, 96) };
                assert!(fd >= 96);
                // SAFETY: only this helper's soft limit is lowered. Its open
                // descriptor above the new limit must still be closed on exec.
                unsafe {
                    let mut limits = std::mem::zeroed::<libc::rlimit>();
                    assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits), 0);
                    limits.rlim_cur = 64;
                    assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limits), 0);
                }
                cmd.env("SNAP_TEST_LEAKED_FD", fd.to_string());
                // Keep the open descriptor until this helper exits.
                cmd
            };
            let log = File::create(path.join("daemon.log")).unwrap();
            let detached = spawn_detached(cmd, log).unwrap();
            let status = detached.detachment;
            let text = drain(detached.ready)
                .recv_timeout(TIMEOUT)
                .unwrap()
                .unwrap();
            assert!(
                text.lines()
                    .any(|line| line.contains(&format!("SNAP_READY {}", detached.pid)))
            );
            assert!(!text.contains("AFTER_RELEASE"));
            publish(&path, "client-ready", format!("{status:?}"));
            park();
        }
        "daemon" => {
            let pid = std::process::id();
            #[cfg(unix)]
            {
                let fd: libc::c_int = std::env::var("SNAP_TEST_LEAKED_FD")
                    .unwrap()
                    .parse()
                    .unwrap();
                // SAFETY: these calls only inspect this helper's session, group, and FDs.
                unsafe {
                    assert_eq!(libc::getsid(0) as u32, pid);
                    assert_eq!(libc::getpgrp() as u32, pid);
                    assert_eq!(libc::fcntl(fd, libc::F_GETFD), -1);
                }
            }
            assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
            eprintln!("SNAP DAEMON LOG");
            release_readiness_pipe(format!("SNAP_READY {pid}\n").as_bytes()).unwrap();
            println!("AFTER_RELEASE");
            io::stdout().flush().unwrap();
            if wait_until(Instant::now() + HELPER_LIFETIME, || {
                Ok(path.join("stop").exists() || !path.exists())
            })
            .unwrap()
                && path.exists()
            {
                publish(&path, "daemon-stopped", "stopped");
            }
        }
        "tree" | "stubborn" | "leave-leaf" => {
            #[cfg(unix)]
            if role == "stubborn" {
                // SAFETY: changes SIGTERM disposition in this test helper only.
                unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
            }
            let child = helper_command(&path, "leaf").spawn().unwrap();
            publish(&path, "tree-ready", child.id().to_string());
            if role == "leave-leaf" {
                // Intentionally leave the descendant in its containing group.
                std::process::exit(0);
            }
            let mut descendant = Guard(child);
            // The leaf stays alive for the group or Job teardown. If a test fails,
            // its own lifetime still ends and this helper reaps it on normal exit.
            let _ = wait_until(Instant::now() + HELPER_LIFETIME, || {
                Ok(descendant.0.try_wait()?.is_some())
            });
        }
        "leaf" => {
            publish(&path, "leaf-ready", "ready");
            park();
        }
        "exit" => {}
        #[cfg(any(target_os = "linux", windows))]
        "parent" => {
            let role = if cfg!(windows) { "tree" } else { "leaf" };
            let mut tree =
                ProcessTree::spawn(helper_command(&path, role), Instant::now() + TIMEOUT).unwrap();
            publish(&path, "root-pid", tree.pid().to_string());
            park();
            let _ = tree.kill(Instant::now() + TIMEOUT);
        }
        _ => panic!("unexpected role {role}"),
    }
}

#[test]
fn detached_daemon_releases_readiness_and_caller_pipes() {
    let fixture = Fixture::new();
    let mut cmd = fixture.command("client");
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut client = Guard(cmd.spawn().unwrap());
    let stdout = drain(client.0.stdout.take().unwrap());
    let stderr = drain(client.0.stderr.take().unwrap());
    let status = fixture.read("client-ready");
    #[cfg(unix)]
    assert_eq!(status, "Full");
    #[cfg(windows)]
    assert!(["Full", "Partial"].contains(&status.as_str()));
    client.kill(Instant::now() + TIMEOUT);
    let pipe_deadline = Instant::now() + TIMEOUT;
    stdout
        .recv_timeout(pipe_deadline.saturating_duration_since(Instant::now()))
        .unwrap()
        .unwrap();
    stderr
        .recv_timeout(pipe_deadline.saturating_duration_since(Instant::now()))
        .unwrap()
        .unwrap();
    assert!(
        fs::read_to_string(fixture.0.join("daemon.log"))
            .unwrap()
            .contains("SNAP DAEMON LOG")
    );
    fs::write(fixture.0.join("stop"), "").unwrap();
    assert_eq!(fixture.read("daemon-stopped"), "stopped");
}

#[cfg(unix)]
#[test]
fn failed_exec_is_reported() {
    let fixture = Fixture::new();
    let missing = Command::new(fixture.0.join("missing"));
    let log = File::create(fixture.0.join("daemon.log")).unwrap();
    assert!(
        matches!(spawn_detached(missing, log), Err(error) if error.kind() == io::ErrorKind::NotFound)
    );
}

#[test]
fn kill_terminates_a_running_tree() {
    let fixture = Fixture::new();
    let mut tree =
        ProcessTree::spawn(fixture.command("stubborn"), Instant::now() + TIMEOUT).unwrap();
    let leaf: u32 = fixture.read("tree-ready").parse().unwrap();
    assert_ne!(tree.pid(), leaf);
    fixture.read("leaf-ready");
    assert!(!tree.root_exited().unwrap());
    #[cfg(windows)]
    let leaf_handle = tree.open_member(leaf).unwrap();
    #[cfg(unix)]
    {
        // SAFETY: read-only query for the PID reported by our test helper.
        assert_eq!(
            unsafe { libc::getpgid(leaf as libc::pid_t) },
            tree.pid() as libc::pid_t
        );
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    let outcome = tree.kill(deadline).unwrap();
    assert_eq!(outcome, KillOutcome::Killed);
    #[cfg(windows)]
    // Job accounting can reach zero before the process handles signal. Keep
    // the Job open and confirm both exits within the original kill deadline.
    assert!(
        wait_until(deadline, || {
            Ok(tree.root_exited()? && windows::has_exited(&leaf_handle)?)
        })
        .unwrap(),
        "root or descendant did not exit by the teardown deadline"
    );
    assert!(Instant::now() <= deadline + Duration::from_millis(250));
}

#[cfg(unix)]
#[test]
fn cooperative_root_exits_after_term() {
    let fixture = Fixture::new();
    let mut tree = ProcessTree::spawn(fixture.command("tree"), Instant::now() + TIMEOUT).unwrap();
    fixture.read("leaf-ready");
    assert_eq!(
        tree.kill(Instant::now() + Duration::from_secs(3)).unwrap(),
        KillOutcome::Exited
    );
}

#[test]
fn expired_deadline_still_initiates_hard_termination() {
    let fixture = Fixture::new();
    let mut tree =
        ProcessTree::spawn(fixture.command("stubborn"), Instant::now() + TIMEOUT).unwrap();
    let leaf: u32 = fixture.read("tree-ready").parse().unwrap();
    fixture.read("leaf-ready");
    #[cfg(windows)]
    let leaf_handle = tree.open_member(leaf).unwrap();
    let start = Instant::now();
    let outcome = tree.kill(start).unwrap();
    assert!(matches!(
        outcome,
        KillOutcome::Killed | KillOutcome::Incomplete
    ));
    assert!(start.elapsed() < Duration::from_millis(500));
    #[cfg(windows)]
    let exited = || windows::has_exited(&leaf_handle);
    #[cfg(unix)]
    let exited = || unix::test_process_exited(leaf);
    assert!(wait_until(Instant::now() + TIMEOUT, exited).unwrap());
    assert_eq!(
        tree.kill(Instant::now() + TIMEOUT).unwrap(),
        KillOutcome::Killed
    );
}

#[test]
fn kill_observes_an_already_exited_root() {
    let fixture = Fixture::new();
    let mut tree = ProcessTree::spawn(fixture.command("exit"), Instant::now() + TIMEOUT).unwrap();
    assert!(wait_until(Instant::now() + TIMEOUT, || tree.root_exited()).unwrap());
    assert_eq!(
        tree.kill(Instant::now() + TIMEOUT).unwrap(),
        KillOutcome::AlreadyExited
    );
}

#[test]
fn kill_sweeps_descendants_after_root_exit() {
    let fixture = Fixture::new();
    let mut tree =
        ProcessTree::spawn(fixture.command("leave-leaf"), Instant::now() + TIMEOUT).unwrap();
    fixture.read("leaf-ready");
    assert!(wait_until(Instant::now() + TIMEOUT, || tree.root_exited()).unwrap());
    #[cfg(unix)]
    assert_eq!(
        tree.kill(Instant::now() + TIMEOUT).unwrap(),
        KillOutcome::AlreadyExited
    );
    #[cfg(windows)]
    assert_eq!(
        tree.kill(Instant::now() + TIMEOUT).unwrap(),
        KillOutcome::Killed
    );
}

#[cfg(windows)]
#[test]
fn breakaway_denied_reports_partial() {
    let fixture = Fixture::new();
    let mut client =
        ProcessTree::spawn(fixture.command("client"), Instant::now() + TIMEOUT).unwrap();
    assert_eq!(fixture.read("client-ready"), "Partial");
    fs::write(fixture.0.join("stop"), "").unwrap();
    fixture.read("daemon-stopped");
    assert_eq!(
        client.kill(Instant::now() + TIMEOUT).unwrap(),
        KillOutcome::Killed
    );
}

#[cfg(windows)]
#[test]
fn closing_private_job_kills_root_and_descendant() {
    let fixture = Fixture::new();
    let tree = ProcessTree::spawn(fixture.command("tree"), Instant::now() + TIMEOUT).unwrap();
    let leaf = fixture.read("tree-ready").parse().unwrap();
    fixture.read("leaf-ready");
    let root = tree.open_member(tree.pid()).unwrap();
    let leaf = tree.open_member(leaf).unwrap();
    drop(tree);
    assert!(
        wait_until(Instant::now() + TIMEOUT, || {
            Ok(windows::has_exited(&root)? && windows::has_exited(&leaf)?)
        })
        .unwrap()
    );
}

#[cfg(windows)]
#[test]
fn windows_job_owner_death_kills_root_and_descendant() {
    let fixture = Fixture::new();
    let mut parent = Guard(fixture.command("parent").spawn().unwrap());
    let root = fixture.read("root-pid").parse().unwrap();
    let leaf = fixture.read("tree-ready").parse().unwrap();
    fixture.read("leaf-ready");
    let root = windows::open_for_exit_test(root).unwrap();
    let leaf = windows::open_for_exit_test(leaf).unwrap();
    assert!(!windows::has_exited(&root).unwrap());
    assert!(!windows::has_exited(&leaf).unwrap());
    parent.kill(Instant::now() + TIMEOUT);
    assert!(
        wait_until(Instant::now() + TIMEOUT, || {
            Ok(windows::has_exited(&root)? && windows::has_exited(&leaf)?)
        })
        .unwrap()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_parent_death_kills_the_root() {
    let fixture = Fixture::new();
    let mut parent = Guard(fixture.command("parent").spawn().unwrap());
    let root: u32 = fixture.read("root-pid").parse().unwrap();
    fixture.read("leaf-ready");
    assert!(!unix::test_process_exited(root).unwrap());
    parent.kill(Instant::now() + TIMEOUT);
    assert!(wait_until(Instant::now() + TIMEOUT, || unix::test_process_exited(root)).unwrap());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_parent_death_follows_the_spawning_thread() {
    let fixture = Fixture::new();
    let cmd = fixture.command("leaf");
    let (send_tree, receive_tree) = mpsc::channel();
    let (stop, stopped) = mpsc::channel();
    thread::spawn(move || {
        let tree = ProcessTree::spawn(cmd, Instant::now() + TIMEOUT).unwrap();
        send_tree.send(tree).unwrap();
        let _ = stopped.recv_timeout(TIMEOUT);
    });
    let mut tree = receive_tree.recv_timeout(TIMEOUT).unwrap();
    fixture.read("leaf-ready");
    assert!(!tree.root_exited().unwrap());
    stop.send(()).unwrap();
    assert!(wait_until(Instant::now() + TIMEOUT, || tree.root_exited()).unwrap());
    assert_eq!(
        tree.kill(Instant::now() + TIMEOUT).unwrap(),
        KillOutcome::AlreadyExited
    );
}
