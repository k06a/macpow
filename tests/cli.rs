//! End-to-end checks of the command-line contract: how the real binary parses
//! its arguments, what it writes and how it ends. The `--json` and TUI tests
//! start the samplers, so they need a Mac; every wait is bounded, so a
//! regression fails the test instead of hanging it.

// The `macpow` binary exists only with the `cli` feature (`required-features`
// in Cargo.toml), but cargo compiles this file and sets `CARGO_BIN_EXE_macpow`
// either way. Without the feature there is no binary to test, so the file
// compiles to nothing instead of failing to start one.
#![cfg(feature = "cli")]

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_macpow");

/// Generous, because other builds may share the machine: start-up alone can
/// take over a second under load.
const LIMIT: Duration = Duration::from_secs(60);

static PTY_SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Starts `macpow` with both output streams captured through pipes.
fn spawn(args: &[&str]) -> Child {
    let _guard = PTY_SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A shell that runs the test suite as a background job starts it with
    // SIGINT ignored, and children inherit that. Give macpow the disposition
    // it has when a user presses Ctrl+C.
    // SAFETY: the closure runs between fork and exec and only calls
    // signal(2), which is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    cmd.spawn().expect("failed to start macpow")
}

/// Waits for the child to exit. Kills it and fails if it outlives `LIMIT`.
fn wait(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait failed") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("macpow was still running after {LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reads the first line of the child's stdout and then closes the pipe, like
/// `head -1` does. Kills the child and fails if no line arrives within `LIMIT`.
fn first_line_then_close(child: &mut Child) -> String {
    let stdout = child.stdout.take().expect("stdout is piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
        // The reader is dropped here, which closes our end of the pipe.
    });
    match rx.recv_timeout(LIMIT) {
        Ok(line) => line,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("macpow printed no line within {LIMIT:?}");
        }
    }
}

/// Everything the (already exited) child wrote to stderr.
fn stderr_of(child: &mut Child) -> String {
    let mut text = String::new();
    child
        .stderr
        .take()
        .expect("stderr is piped")
        .read_to_string(&mut text)
        .expect("stderr is not UTF-8");
    text
}

#[test]
fn version_prints_the_package_version() {
    let child = {
        let _guard = PTY_SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Command::new(BIN)
            .arg("--version")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start macpow")
    };
    let out = child.wait_with_output().expect("wait failed");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        concat!("macpow ", env!("CARGO_PKG_VERSION"))
    );
}

/// Unvalidated, `--interval 0` made `--json` write duplicates as fast as the
/// pipe took them, while the samplers silently ran at 100 ms.
#[test]
fn interval_outside_100_to_60000_ms_is_rejected() {
    for value in ["0", "99", "60001"] {
        // No --json and no terminal: even without the validation this run
        // could not get as far as producing output.
        let mut child = spawn(&["--interval", value]);
        let status = wait(&mut child);
        let stderr = stderr_of(&mut child);
        assert_eq!(status.code(), Some(2), "--interval {value}: {stderr}");
        assert!(
            stderr.contains("100..=60000"),
            "--interval {value}: {stderr}"
        );
    }
}

/// `--dump` used to print the failure and still exit 0, so a script could not
/// tell a failed dump from a successful one.
#[test]
fn dump_exits_non_zero_when_ioreport_is_unavailable() {
    // IOReport reaches the kernel through an IOKit user client; deny those.
    const PROFILE: &str = "(version 1)(allow default)(deny iokit-open)";
    let sandboxed = |program: &str, args: &[&str]| {
        let child = {
            let _guard = PTY_SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            Command::new("/usr/bin/sandbox-exec")
                .args(["-p", PROFILE, program])
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?
        };
        child.wait_with_output()
    };
    // sandbox-exec does not nest, so it fails when the tests themselves run
    // inside a sandbox. Nothing can be checked then.
    if !matches!(sandboxed("/usr/bin/true", &[]), Ok(out) if out.status.success()) {
        eprintln!("skipped: sandbox-exec is not usable here");
        return;
    }

    let out = sandboxed(BIN, &["--dump"]).expect("failed to start sandbox-exec");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Failed to initialize IOReport"),
        "stderr: {stderr}"
    );
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
}

/// Ctrl+C while the reader is not keeping up used to run `process::exit` in
/// the signal handler and abort with "RefCell already borrowed" (exit 134).
#[test]
fn json_sigint_with_a_stalled_reader_ends_by_the_signal() {
    let mut child = spawn(&["--json", "--interval", "100"]);
    // Nobody reads stdout, so the pipe fills up and macpow blocks in write().
    std::thread::sleep(Duration::from_millis(2500));
    // SAFETY: kill(2) on the PID of a child we spawned and have not reaped.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };

    let status = wait(&mut child);
    let stderr = stderr_of(&mut child);
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert_eq!(status.signal(), Some(libc::SIGINT), "status: {status:?}");
}

/// `macpow --json | head -1`: the reader gets one whole object, and macpow
/// ends quietly when its next write finds the pipe closed. It used to print
/// the first line of a pretty-printed object and then panic (exit 101).
#[test]
fn json_is_one_object_per_line_and_a_closed_pipe_ends_cleanly() {
    let mut child = spawn(&["--json", "--interval", "100"]);
    let line = first_line_then_close(&mut child);
    let status = wait(&mut child);
    let stderr = stderr_of(&mut child);

    assert!(line.ends_with('\n'), "first line: {line:?}");
    let value: serde_json::Value =
        serde_json::from_str(&line).expect("the first line is not one complete JSON value");
    assert!(value.is_object(), "first line: {line:?}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert_eq!(status.code(), Some(0), "status: {status:?}");
}

/// `macpow --dump-smc | head -1` and `macpow --dump | head -1`: a reader that
/// has seen enough is a normal way for a dump to end, as it is for `--json`.
/// Both used to panic in `println!` (exit 101).
#[test]
fn dumps_end_cleanly_when_their_reader_closes_the_pipe() {
    for flag in ["--dump-smc", "--dump"] {
        let mut child = spawn(&[flag]);
        let line = first_line_then_close(&mut child);
        let status = wait(&mut child);
        let stderr = stderr_of(&mut child);
        if line.is_empty() {
            // No SMC or no IOReport here (a virtual machine): the dump fails
            // before it writes a line, and says so.
            assert_eq!(status.code(), Some(1), "{flag}: {stderr}");
            assert!(!stderr.contains("panicked"), "{flag}: {stderr}");
            eprintln!("skipped {flag}: {}", stderr.trim());
            continue;
        }
        assert!(!stderr.contains("panicked"), "{flag}: {stderr}");
        assert_eq!(status.code(), Some(0), "{flag}: {status:?} {stderr}");
    }
}

/// A complete dump is far more than a pipe buffer holds, and every line of
/// it arrives.
#[test]
fn smc_dump_lists_every_key_once() {
    let mut child = spawn(&["--dump-smc"]);
    let mut text = String::new();
    child
        .stdout
        .take()
        .expect("stdout is piped")
        .read_to_string(&mut text)
        .expect("the dump is UTF-8");
    let status = wait(&mut child);
    let stderr = stderr_of(&mut child);
    if status.code() == Some(1) && text.is_empty() {
        eprintln!("skipped: {}", stderr.trim());
        return;
    }
    assert_eq!(status.code(), Some(0), "{stderr}");
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert!(keys.len() > 100, "{} keys", keys.len());
    assert_eq!(keys.len(), text.lines().count(), "a line without a key");
    assert!(keys.contains(&"#KEY"), "the key count is one of the keys");
    let mut unique = keys.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), keys.len(), "a key is listed twice");
}

/// Runs macpow to its end and returns its exit status, stdout and stderr.
fn run_to_end(args: &[&str]) -> (ExitStatus, String, String) {
    let mut child = spawn(args);
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout is piped")
        .read_to_string(&mut stdout)
        .expect("stdout is UTF-8");
    let status = wait(&mut child);
    let stderr = stderr_of(&mut child);
    assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
    (status, stdout, stderr)
}

/// `--json --count N`: a script gets N lines and an exit, with no need to
/// interrupt macpow. Every line says which of its values are readings.
#[test]
fn json_count_ends_after_that_many_lines() {
    let (status, stdout, stderr) = run_to_end(&["--json", "--interval", "100", "--count", "3"]);
    assert_eq!(status.code(), Some(0), "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    for line in lines {
        let value: serde_json::Value = serde_json::from_str(line).expect("one JSON value");
        let sources = value["sources"].as_object().expect("a `sources` object");
        for field in [
            "soc",
            "sys_power_w",
            "backlight_power_w",
            "adapter_power_w",
            "wifi_power_w",
            "usb_power_smc_w",
            "fans",
            "temperatures",
            "display",
            "keyboard",
            "audio",
        ] {
            let state = sources[field].as_str().unwrap_or_default();
            assert!(
                ["pending", "ok", "absent"].contains(&state),
                "sources.{field} = {:?}",
                sources[field]
            );
            // The power sensors of the SMC: one that is not there, or not
            // read yet, reads zero and never a number.
            if field.ends_with("_w") && state != "ok" {
                assert_eq!(value[field].as_f64(), Some(0.0), "{field} is {state}");
            }
        }
    }

    // Only with --json, and at least one line.
    for args in [&["--count", "3"][..], &["--json", "--count", "0"][..]] {
        let (status, stdout, stderr) = run_to_end(args);
        assert_eq!(status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stdout.is_empty(), "{args:?}: {stdout}");
    }
}

/// What `--dump-smc` prints is made to be published: nothing that this test
/// can read from the machine as its own identifier is in it.
#[test]
fn smc_dump_keeps_the_serial_numbers_to_itself() {
    use macpow::diagnostics::{find_identifier, machine_identifiers};

    let (status, text, stderr) = run_to_end(&["--dump-smc"]);
    if status.code() == Some(1) && text.is_empty() {
        eprintln!("skipped: {}", stderr.trim());
        return;
    }
    assert_eq!(status.code(), Some(0), "{stderr}");
    let identifiers = machine_identifiers();
    assert_eq!(find_identifier(&text, &identifiers), None);

    // The keys that hold a serial number, or may hold one, are listed with
    // their size and without their bytes, and macpow says that it left
    // something out.
    let blanked: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("(bytes xx"))
        .collect();
    for line in &blanked {
        let bytes = line.split("(bytes ").nth(1).unwrap_or_default();
        assert!(
            bytes.trim_end_matches(')').split(' ').all(|b| b == "xx"),
            "{line}"
        );
    }
    let has_serial_key = text
        .lines()
        .any(|line| ["BMSN", "bey0"].contains(&line.split_whitespace().next().unwrap_or("")));
    // (Other keys are blanked too where they hold an identifier of the
    // machine, so there may be more than the listed ones.)
    assert!(!has_serial_key || !blanked.is_empty(), "{blanked:?}");
    assert_eq!(
        stderr.contains("are left out"),
        !blanked.is_empty(),
        "{stderr}"
    );

    // With --unredacted the bytes are there: it is the redaction that keeps
    // them out, not their absence from the SMC.
    let (status, raw, stderr) = run_to_end(&["--dump-smc", "--unredacted"]);
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert!(!raw.contains("(bytes xx"));
    assert_eq!(raw.lines().count(), text.lines().count());
    // (Without a battery nothing in the SMC has to match: keys are also
    // blanked because nobody knows what they hold.)
    let has_battery = identifiers.iter().any(|id| id.what.contains("battery"));
    if has_serial_key && has_battery {
        assert!(find_identifier(&raw, &identifiers).is_some());
    }

    // The flag belongs to --dump-smc.
    let (status, _, stderr) = run_to_end(&["--unredacted"]);
    assert_eq!(status.code(), Some(2), "{stderr}");
}

/// `--report DIR` writes the two dumps into the directory of this Mac and
/// prints where that is.
#[test]
fn report_writes_both_dumps_into_this_macs_directory() {
    use macpow::diagnostics::{find_identifier, machine_identifiers, machine_label};

    let parent = std::env::temp_dir().join(format!("macpow-report-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&parent);
    let (status, stdout, stderr) = run_to_end(&["--report", parent.to_str().unwrap()]);
    if status.code() == Some(1) {
        // No IOReport or no SMC (a virtual machine): nothing is written.
        assert!(!parent.join(machine_label()).exists(), "{stderr}");
        eprintln!("skipped: {}", stderr.trim());
        return;
    }
    assert_eq!(status.code(), Some(0), "{stderr}");
    let dir = parent.join(machine_label());
    assert_eq!(stdout.trim_end(), dir.to_str().unwrap(), "{stderr}");

    let ioreport = std::fs::read_to_string(dir.join("ioreport.txt")).unwrap();
    let smc = std::fs::read_to_string(dir.join("smc.txt")).unwrap();
    assert!(
        ioreport.contains("--- DVFS frequency tables ---"),
        "{ioreport}"
    );
    assert!(smc
        .lines()
        .any(|line| line.trim_start().starts_with("#KEY")));
    let identifiers = machine_identifiers();
    assert_eq!(find_identifier(&ioreport, &identifiers), None);
    assert_eq!(find_identifier(&smc, &identifiers), None);
    assert_eq!(
        stderr.contains("none found"),
        !identifiers.is_empty(),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&parent);
}

/// `macpow run -- <command>`: the command runs with macpow's own stdout,
/// macpow reports to stderr and ends with the command's exit status.
#[test]
fn run_reports_on_a_command_and_passes_its_exit_status_on() {
    // About a second of work in the shell itself.
    const BUSY: &str = "i=0; while [ $i -lt 400000 ]; do i=$((i+1)); done; echo done; exit 7";
    let (status, stdout, stderr) = run_to_end(&["run", "--", "/bin/sh", "-c", BUSY]);
    assert_eq!(status.code(), Some(7), "{stderr}");
    assert_eq!(stdout, "done\n");
    let mut lines = stderr.lines();
    let first = lines.next().unwrap_or_default();
    assert!(
        first.starts_with("macpow: /bin/sh -c i=0; while"),
        "{stderr}"
    );
    assert!(first.ends_with(", exit status 7"), "{stderr}");
    assert!(stderr.contains("\n  energy  ≈ "), "{stderr}");
    assert!(stderr.contains("\n    CPU   ≈ "), "{stderr}");
    assert!(stderr.contains("\n  seen    1 process and "), "{stderr}");

    // A command that is over before a scan sees it: no number is made up.
    let (status, _, stderr) = run_to_end(&["run", "--", "/usr/bin/true"]);
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("exit status 0"), "{stderr}");
    assert!(
        stderr.contains("energy  not measured") || stderr.contains("energy  ≈ "),
        "{stderr}"
    );

    // Ended by a signal: the status a shell would report.
    let (status, _, stderr) = run_to_end(&["run", "--", "/bin/sh", "-c", "kill -TERM $$"]);
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{stderr}");
    assert!(stderr.contains("killed by signal 15"), "{stderr}");

    // A command that cannot be started, and no command at all.
    let (status, _, stderr) = run_to_end(&["run", "--", "/nonexistent/macpow-test-command"]);
    assert_eq!(status.code(), Some(127), "{stderr}");
    assert!(stderr.contains("cannot run"), "{stderr}");
    let (status, _, stderr) = run_to_end(&["run"]);
    assert_eq!(status.code(), Some(2), "{stderr}");
}

const LEAVE_ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049l";
const MOUSE_REPORTING_OFF: &[u8] = b"\x1b[?1000l";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// How the TUI is attached to its pseudo-terminal.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Attach {
    /// As stdin, stdout and stderr only. The terminal controls no session, so
    /// nobody is sent a SIGHUP when it goes away.
    Stdio,
    /// macpow leads a session of its own that the terminal controls: it is
    /// sent a SIGHUP when the terminal goes away.
    SessionLeader,
    /// A shell leads that session and runs macpow in the foreground, the way
    /// macpow is normally started. `Tui::child` is the shell.
    UnderShell,
}

/// Whether `file` has something to read (or has reached its end) within `timeout`.
fn readable_within(file: &File, timeout: Duration) -> bool {
    let mut poll_fd = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll_fd` is one valid `pollfd`, and 1 is the count passed.
    unsafe { libc::poll(&mut poll_fd, 1, timeout.as_millis() as libc::c_int) > 0 }
}

/// Waits until no process has the PID `pid` any more. Kills the process and
/// fails if it outlives `LIMIT`. For a process that is not our child, so that
/// `Child::try_wait` cannot be asked.
fn wait_until_gone(pid: libc::pid_t) {
    let deadline = Instant::now() + LIMIT;
    // SAFETY: signal 0 delivers nothing, it only checks that the PID exists.
    while unsafe { libc::kill(pid, 0) } == 0 {
        if Instant::now() >= deadline {
            // SAFETY: kill(2) on a PID that the check above just found alive.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!("macpow was still running after {LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The TUI running on a pseudo-terminal, with everything it writes recorded.
struct Tui {
    child: Child,
    /// Our end of the pseudo-terminal; writing to it types into the TUI.
    /// `None` once `close_terminal` has closed it.
    keyboard: Option<File>,
    screen: Arc<Mutex<Vec<u8>>>,
    /// Tells the recording thread to give up its copy of our end.
    closed: Arc<AtomicBool>,
    recorder: Option<JoinHandle<()>>,
}

impl Tui {
    fn start() -> Self {
        Self::start_as(Attach::Stdio)
    }

    fn start_as(attach: Attach) -> Self {
        // Guard `openpty` + `FD_CLOEXEC` + `spawn` across parallel test threads:
        // `openpty(3)` has no atomic `O_CLOEXEC` flag on macOS, so without a lock
        // a concurrent `Command::spawn` on another test thread can inherit `master`
        // before `fcntl(FD_CLOEXEC)` runs and keep the PTY open after `close_terminal`.
        let spawn_guard = PTY_SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let (mut master, mut slave) = (0, 0);
        let mut size = libc::winsize {
            ws_row: 50,
            ws_col: 160,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty(3) stores two new descriptors in the out-parameters
        // and reads the window size; it accepts null for the name and termios.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        // openpty leaves both descriptors inheritable. macpow must get the
        // terminal as its stdin, stdout and stderr and nothing else: with a
        // copy of our end in its hands, the terminal would never close for it.
        for fd in [master, slave] {
            // SAFETY: fcntl(2) on a descriptor that was just created.
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(rc, 0, "fcntl failed");
        }
        // SAFETY: both descriptors were just created and have no other owner.
        let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };

        let mut command = if attach == Attach::UnderShell {
            let mut shell = Command::new("/bin/sh");
            // Two commands, so that the shell stays and waits for macpow
            // instead of replacing itself with it.
            shell.args(["-c", "\"$0\"; exit 0", BIN]);
            shell
        } else {
            Command::new(BIN)
        };
        command
            .stdin(slave.try_clone().expect("dup"))
            .stdout(slave.try_clone().expect("dup"))
            .stderr(slave);
        if attach != Attach::Stdio {
            // SAFETY: the closure runs between fork and exec, when stdin
            // already is the terminal, and only calls setsid(2) and ioctl(2),
            // which are async-signal-safe.
            unsafe {
                command.pre_exec(|| {
                    let no_argument: libc::c_int = 0;
                    if libc::setsid() == -1
                        || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, no_argument) == -1
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let child = command.spawn().expect("failed to start macpow");
        // Our copies of the terminal side must not outlive this function: as
        // long as one is open, macpow closing its own goes unnoticed.
        drop(command);
        drop(spawn_guard);

        let screen = Arc::new(Mutex::new(Vec::new()));
        let recording = Arc::clone(&screen);
        let closed = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&closed);
        let mut output = master.try_clone().expect("dup");
        let recorder = std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            // Ends with EOF or an error once macpow has closed its side, or
            // when the test closes the terminal. Closing it takes closing
            // this copy of our end too, so the read must never block.
            while !stop.load(Ordering::Relaxed) {
                if !readable_within(&output, Duration::from_millis(20)) {
                    continue;
                }
                match output.read(&mut chunk) {
                    Ok(n @ 1..) => recording.lock().unwrap().extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
        });
        Tui {
            child,
            keyboard: Some(master),
            screen,
            closed,
            recorder: Some(recorder),
        }
    }

    /// Types `keys` into the TUI.
    fn type_keys(&mut self, keys: &[u8]) {
        self.keyboard
            .as_mut()
            .expect("the terminal is closed")
            .write_all(keys)
            .expect("typing into the TUI");
    }

    /// Closes our end of the pseudo-terminal. To the TUI that is its terminal
    /// going away: the window was closed or the connection to it dropped.
    fn close_terminal(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        if let Some(recorder) = self.recorder.take() {
            recorder.join().expect("the recording thread panicked");
        }
        self.keyboard = None;
    }

    /// The PID of the macpow that the shell of `Attach::UnderShell` runs.
    fn pid_under_shell(&self) -> libc::pid_t {
        let child = {
            let _guard = PTY_SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            Command::new("/usr/bin/pgrep")
                .args(["-P", &self.child.id().to_string()])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("failed to run pgrep")
        };
        let children = child.wait_with_output().expect("pgrep wait failed");
        let children = String::from_utf8_lossy(&children.stdout);
        children
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("the shell should have one child, pgrep found {children:?}"))
    }

    /// Polls the recording until `done` accepts it; fails after `LIMIT`.
    fn wait_until(&self, what: &str, done: impl Fn(&[u8]) -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done(&self.screen.lock().unwrap()) {
            assert!(Instant::now() < deadline, "the TUI never {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_first_frame(&self) {
        self.wait_until("drew its footer", |screen| contains(screen, b"quit"));
    }

    /// The terminal must end up the way a shell needs it: the very last thing
    /// written is "leave the alternate screen", after mouse reporting is off.
    fn assert_terminal_restored(&self) {
        self.wait_until("left the alternate screen", |screen| {
            screen.ends_with(LEAVE_ALTERNATE_SCREEN)
        });
        assert!(contains(&self.screen.lock().unwrap(), MOUSE_REPORTING_OFF));
    }
}

impl Drop for Tui {
    /// A failed assertion must not leave a TUI process behind.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// SIGTERM (`kill`, a supervisor, `brew upgrade`) used to end the TUI on the
/// spot and leave the shell in raw mode on the alternate screen.
#[test]
fn tui_sigterm_restores_the_terminal() {
    let mut tui = Tui::start();
    tui.wait_for_first_frame();
    // SAFETY: kill(2) on the PID of a child we spawned and have not reaped.
    unsafe { libc::kill(tui.child.id() as libc::pid_t, libc::SIGTERM) };

    let status = wait(&mut tui.child);
    assert_eq!(status.code(), Some(0), "status: {status:?}");
    tui.assert_terminal_restored();
}

#[test]
fn tui_quit_key_restores_the_terminal_and_exits_0() {
    let mut tui = Tui::start();
    tui.wait_for_first_frame();
    tui.type_keys(b"q");

    let status = wait(&mut tui.child);
    assert_eq!(status.code(), Some(0), "status: {status:?}");
    tui.assert_terminal_restored();
}

/// Closing the terminal window, or losing the connection to it, used to leave
/// macpow behind with one core at 100 %: crossterm's event reader never returns
/// once the terminal reads as end of file. Both with the SIGHUP that a
/// controlling terminal sends on its way out and without it.
#[test]
fn tui_exits_when_its_terminal_is_closed() {
    for attach in [Attach::Stdio, Attach::SessionLeader] {
        let mut tui = Tui::start_as(attach);
        tui.wait_for_first_frame();
        tui.close_terminal();

        let status = wait(&mut tui.child);
        // 0 when the wait for input finds the terminal gone, 1 when a frame
        // that was being drawn at that moment fails to reach it first. Not a
        // panic (101): there is no terminal left to report anything to.
        assert!(
            matches!(status.code(), Some(0 | 1)),
            "{attach:?}: {status:?}"
        );
    }
}

/// The other way to lose a terminal: the shell dies (`kill -9`, a crash) while
/// the terminal emulator lives on. The kernel then takes the terminal away
/// from whatever the shell was running, and macpow used to spin on that too.
#[test]
fn tui_exits_when_its_shell_is_killed() {
    let mut tui = Tui::start_as(Attach::UnderShell);
    tui.wait_for_first_frame();
    let macpow = tui.pid_under_shell();
    tui.child.kill().expect("killing the shell");
    wait(&mut tui.child);

    wait_until_gone(macpow);
}

#[test]
fn tui_rapid_scroll_tab_switch_and_click_burst_stays_instantaneous() {
    let mut tui = Tui::start();
    tui.wait_for_first_frame();

    let burst_start = Instant::now();
    // Blast 250+ rapid scroll keys, tab switches (`1`..`5`, `m`, `Tab`), sort cycles (`s`),
    // and SGR mouse clicks across rows over the real PTY, followed immediately by `q`.
    let mut payload = Vec::with_capacity(900);
    for step in 0..20 {
        payload.extend_from_slice(b"jjkk12345ms\t");
        let row = 4 + (step % 16);
        payload.extend_from_slice(format!("\x1b[<65;24;{row}M\x1b[<0;24;{row}M").as_bytes());
    }
    payload.push(b'q');
    tui.type_keys(&payload);

    let status = wait(&mut tui.child);
    let elapsed = burst_start.elapsed();
    assert_eq!(status.code(), Some(0), "status: {status:?}");
    tui.assert_terminal_restored();
    assert!(
        elapsed < Duration::from_secs(5),
        "PTY interactive burst took too long ({elapsed:?}), indicating event/render lag"
    );
}
