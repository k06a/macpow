use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How often a child that has closed stdout is polled for its exit status.
const EXIT_POLL: Duration = Duration::from_millis(1);

/// Run a command and return its exit status and stdout, or `None` if it cannot
/// be started or has not finished within `timeout` (it is then killed).
///
/// Pass `program` as an absolute path: a bare name is looked up in the caller's
/// `PATH`, so the result would depend on the environment macpow is started from.
///
/// stderr is discarded; `Output::stderr` is always empty.
pub fn command_output_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<Output> {
    let mut child = Command::new(program)
        .args(args)
        // Only stdout is piped. A pipe that nobody reads blocks the child as
        // soon as it holds 64 KiB, and an inherited stdin would let the child
        // read the user's keystrokes from under the TUI.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let output = collect_output(&mut child, Instant::now() + timeout);
    if output.is_none() {
        // Timed out or failed: leave neither a running child nor a zombie.
        let _ = child.kill();
        let _ = child.wait();
    }
    output
}

/// Read the child's stdout to its end, then collect the exit status. `None`
/// if either does not happen before `deadline`; the child is left as it is.
fn collect_output(child: &mut Child, deadline: Instant) -> Option<Output> {
    let mut pipe = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    // The pipe has to be drained while the child runs: reading it only after
    // the exit deadlocks on any output larger than the pipe buffer. A helper
    // thread does the blocking read so that this thread can keep the deadline.
    // After a timeout the helper ends when the pipe closes, which is when the
    // child is killed (or, if it left descendants holding the pipe, when the
    // last of them exits).
    std::thread::Builder::new()
        .name("child-stdout".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let read = pipe.read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send(read);
        })
        .ok()?;
    // `None` when the deadline passes first, and when the read fails.
    let stdout = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?
        .ok()?;

    // End of stdout almost always means the child is exiting, but it may also
    // have closed stdout and carried on, so the wait stays bounded as well.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Some(Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                })
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(EXIT_POLL),
            _ => return None,
        }
    }
}

/// Runs `program` with `input` on its stdin and extra environment variables
/// `env`, and reports whether it exited successfully within `timeout`. Its
/// output is discarded. However it ends, no child is left behind, running
/// or as a zombie.
///
/// Meant for small inputs (a clipboard text): the input is written before
/// the wait starts, so one larger than the pipe buffer (64 KiB) is only
/// bounded by `timeout` once the child has read it.
pub fn feed_command_timeout(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    input: &[u8],
    timeout: Duration,
) -> bool {
    use std::io::Write;

    let Ok(mut child) = Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    // Dropping the handle at the end of the statement closes the pipe, which
    // is what tells the child that the input is complete.
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(input).is_ok());
    let exited_ok = written
        && loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(EXIT_POLL),
                _ => break false,
            }
        };
    if !exited_ok {
        // Failed to take the input, still running, or exited with an error:
        // make sure it is gone and reaped (both are no-ops after an exit).
        let _ = child.kill();
        let _ = child.wait();
    }
    exited_ok
}

/// How a child process ended, with the CPU time the kernel accounts to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildExit {
    /// Its exit code, or `None` if a signal ended it.
    pub code: Option<i32>,
    /// The signal that ended it, if one did.
    pub signal: Option<i32>,
    /// User and system CPU time of the child and of every descendant that
    /// was waited for, all the way down (`ru_utime + ru_stime` of `wait4`).
    pub cpu_time: Duration,
}

/// Reaps the child `pid` of this process if it has ended, without waiting.
/// `Ok(None)` while it runs.
///
/// A child can be reaped once: after `Some`, a `std::process::Child` for the
/// same pid must not be waited for (it would wait for whatever process has
/// the pid by then).
pub fn try_wait_child(pid: u32) -> std::io::Result<Option<ChildExit>> {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let mut status: libc::c_int = 0;
    // SAFETY: `rusage` is a plain C struct of integers; all zeros is a valid
    // value of it.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: `status` and `usage` are valid for `wait4` to write to.
        let reaped = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) };
        if reaped == 0 {
            return Ok(None);
        }
        if reaped == pid {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    let seconds = |t: libc::timeval| {
        Duration::new(
            u64::try_from(t.tv_sec).unwrap_or(0),
            u32::try_from(t.tv_usec).unwrap_or(0).saturating_mul(1000),
        )
    };
    let exited = libc::WIFEXITED(status);
    Ok(Some(ChildExit {
        code: exited.then(|| libc::WEXITSTATUS(status)),
        signal: (!exited && libc::WIFSIGNALED(status)).then(|| libc::WTERMSIG(status)),
        cpu_time: seconds(usage.ru_utime) + seconds(usage.ru_stime),
    }))
}

/// Why [`send_sigterm`] sent nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalError {
    /// The process has exited, or its pid has since been given to another
    /// process: the one that was meant no longer exists.
    Gone,
    /// The process belongs to another user, or is one macpow never signals
    /// (pid 0 and 1; non-positive pids would address whole process groups).
    NotPermitted,
    /// Any other failure, with its `errno`.
    Os(i32),
}

impl SignalError {
    fn from_errno(errno: Option<i32>) -> Self {
        match errno {
            Some(libc::ESRCH) => Self::Gone,
            Some(libc::EPERM) => Self::NotPermitted,
            other => Self::Os(other.unwrap_or(0)),
        }
    }
}

/// When the process that has `pid` now was started, as `proc_pid_rusage`
/// reports it (`ri_proc_start_abstime`). Together with the pid this names one
/// process: a pid is reused, a start time under the same pid is not.
pub fn process_start_abstime(pid: i32) -> std::io::Result<u64> {
    // SAFETY: an all-zero `rusage_info_v4` is a valid value of that plain C
    // struct of integers.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a writable `rusage_info_v4`, the buffer the kernel
    // fills for the flavor `RUSAGE_INFO_V4`.
    let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.ri_proc_start_abstime)
}

/// Sends `SIGTERM` to the process that has `pid` and was started at
/// `start_abstime` (as [`process_start_abstime`] reports it; 0 if unknown).
///
/// A pid shown on screen can belong to a different process by the time its
/// row is acted on: the process exits and the pid is handed out again. So the
/// start time is read once more here, immediately before the signal, and
/// nothing is sent when it differs. macOS cannot signal by anything but a
/// pid, so a reuse in the microseconds between that check and `kill` is
/// still possible; what is ruled out is the far longer time a confirmation
/// prompt stays on screen.
pub fn send_sigterm(pid: i32, start_abstime: u64) -> Result<(), SignalError> {
    if pid <= 1 {
        return Err(SignalError::NotPermitted);
    }
    if start_abstime != 0 {
        match process_start_abstime(pid) {
            Ok(current) if current == start_abstime => {}
            Ok(_) => return Err(SignalError::Gone),
            Err(error) => return Err(SignalError::from_errno(error.raw_os_error())),
        }
    }
    // SAFETY: `libc::kill` takes plain integers (`pid_t` and `SIGTERM`) and has
    // no memory safety preconditions.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        let errno = std::io::Error::last_os_error().raw_os_error();
        Err(SignalError::from_errno(errno))
    }
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut libc::c_void;
    fn TISGetInputSourceProperty(
        input_source: *mut libc::c_void,
        property_key: *const libc::c_void,
    ) -> *mut libc::c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const libc::c_void;
    fn UCKeyTranslate(
        key_layout_ptr: *const u8,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        key_translate_options: u32,
        dead_key_state: *mut u32,
        max_string_length: usize,
        actual_string_length: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
    fn LMGetKbdType() -> u8;
}

/// What the active keyboard layout says about a typed character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutKey {
    /// The key that types the character, named by the character macpow binds
    /// to that key on an ANSI keyboard (`q` for the key left of W, whatever
    /// the layout prints on it). `None`: none of macpow's keys types it.
    pub ascii: Option<char>,
    /// Whether the layout types Latin letters with its letter keys (ABC,
    /// Dvorak, AZERTY, German …) as opposed to another script.
    pub latin_layout: bool,
}

/// The virtual key codes of the keys macpow binds, with the ASCII character
/// of the key on an ANSI keyboard: unshifted, and shifted where the shifted
/// character is bound too (`\0`: it is not).
const VK_TO_ASCII: &[(u16, char, char)] = &[
    (0, 'a', 'a'),
    (11, 'b', 'b'),
    (8, 'c', 'c'),
    (2, 'd', 'd'),
    (14, 'e', 'e'),
    (3, 'f', 'f'),
    (5, 'g', 'g'),
    (4, 'h', 'h'),
    (34, 'i', 'i'),
    (38, 'j', 'j'),
    (40, 'k', 'k'),
    (37, 'l', 'l'),
    (46, 'm', 'm'),
    (45, 'n', 'n'),
    (31, 'o', 'o'),
    (35, 'p', 'p'),
    (12, 'q', 'q'),
    (15, 'r', 'r'),
    (1, 's', 's'),
    (17, 't', 't'),
    (32, 'u', 'u'),
    (9, 'v', 'v'),
    (13, 'w', 'w'),
    (7, 'x', 'x'),
    (16, 'y', 'y'),
    (6, 'z', 'z'),
    (44, '/', '?'),
    (24, '=', '+'),
    (27, '-', '-'),
    // The tab keys 1 to 5 (kVK_ANSI_1 … kVK_ANSI_5; 22 is the 6 key).
    (18, '1', '\0'),
    (19, '2', '\0'),
    (20, '3', '\0'),
    (21, '4', '\0'),
    (23, '5', '\0'),
];
/// The first 26 entries of [`VK_TO_ASCII`] are the letter keys.
const LETTER_KEYS: usize = 26;

/// One keyboard layout as macpow needs it: what each bound key types.
struct LayoutTable {
    /// (what the key types, lower-cased; the ASCII character of the key)
    typed: Vec<(String, char)>,
    latin: bool,
}

/// Looks up `target`, a character that was typed, in the active macOS
/// keyboard layout (Carbon `UCKeyTranslate`): which of macpow's keys types
/// it, and whether the layout is a Latin one.
///
/// `None` when the layout cannot be asked: off the main thread (the Text
/// Input Source calls must run there), or when it has no key table.
pub fn layout_key(target: char) -> Option<LayoutKey> {
    // SAFETY: `pthread_main_np()` has no preconditions; Carbon's TIS APIs assert
    // the main dispatch queue (`pthread_main_np() == 1`), which holds on the TUI
    // thread and returns `None` cleanly on worker test threads.
    if unsafe { libc::pthread_main_np() } != 1 {
        return None;
    }
    std::thread_local! {
        // The table of the layout whose data sits at the address in `.0`.
        static CACHE: std::cell::RefCell<(usize, LayoutTable)> = const {
            std::cell::RefCell::new((0, LayoutTable { typed: Vec::new(), latin: false }))
        };
    }
    let target_low: String = target.to_lowercase().collect();
    // SAFETY: `src` is owned via the Create/Copy rule and released before return;
    // `data` is borrowed from `src` and remains valid for the duration of this block,
    // and `utf16` provides capacity `utf16.len()` to `UCKeyTranslate`.
    unsafe {
        let src = TISCopyCurrentKeyboardLayoutInputSource();
        if src.is_null() {
            return None;
        }
        let data = TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData);
        let result = if !data.is_null() {
            let ptr = core_foundation_sys::data::CFDataGetBytePtr(data as _);
            if !ptr.is_null() {
                let ptr_addr = ptr as usize;
                CACHE.with(|cell| {
                    let mut guard = cell.borrow_mut();
                    if guard.0 != ptr_addr {
                        guard.0 = ptr_addr;
                        guard.1.typed.clear();
                        guard.1.latin = false;
                        let kbd_type = LMGetKbdType() as u32;
                        for (index, &(vk, unshifted_out, shifted_out)) in
                            VK_TO_ASCII.iter().enumerate()
                        {
                            for (mod_state, mapped) in [(0u32, unshifted_out), (2u32, shifted_out)]
                            {
                                if mapped == '\0' {
                                    continue;
                                }
                                let mut dead: u32 = 0;
                                let mut len: usize = 0;
                                let mut utf16 = [0u16; 4];
                                let rc = UCKeyTranslate(
                                    ptr,
                                    vk,
                                    0,
                                    mod_state,
                                    kbd_type,
                                    1,
                                    &mut dead,
                                    utf16.len(),
                                    &mut len,
                                    utf16.as_mut_ptr(),
                                );
                                if rc == 0 && len > 0 {
                                    let s =
                                        String::from_utf16_lossy(&utf16[..len.min(utf16.len())]);
                                    // A letter key that types a Latin letter
                                    // makes this a Latin layout.
                                    if index < LETTER_KEYS
                                        && mod_state == 0
                                        && s.len() == 1
                                        && s.as_bytes()[0].is_ascii_alphabetic()
                                    {
                                        guard.1.latin = true;
                                    }
                                    guard.1.typed.push((s.to_lowercase(), mapped));
                                }
                            }
                        }
                    }
                    Some(LayoutKey {
                        ascii: guard
                            .1
                            .typed
                            .iter()
                            .find(|(low, _)| *low == target_low)
                            .map(|(_, ch)| *ch),
                        latin_layout: guard.1.latin,
                    })
                })
            } else {
                None
            }
        } else {
            None
        };
        core_foundation_sys::base::CFRelease(src as _);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generous: the tests only need it to be far above a healthy child's run
    /// time and far below "hangs forever".
    const TIMEOUT: Duration = Duration::from_secs(10);

    fn sh(script: &str, timeout: Duration) -> Option<Output> {
        command_output_timeout("/bin/sh", &["-c", script], timeout)
    }

    #[test]
    fn returns_stdout_and_exit_status() {
        let out = sh("printf hello", TIMEOUT).expect("sh runs");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello");

        let out = sh("printf partial; exit 3", TIMEOUT).expect("sh runs");
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(out.stdout, b"partial");
    }

    #[test]
    fn output_larger_than_the_pipe_buffer_is_returned_in_full() {
        // 1 MiB is 16 times the 64 KiB pipe buffer.
        let out = sh("/usr/bin/head -c 1048576 /dev/zero", TIMEOUT).expect("no deadlock");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 1_048_576);
    }

    #[test]
    fn stderr_is_discarded_without_blocking_the_child() {
        let out = sh("/usr/bin/head -c 200000 /dev/zero >&2; printf ok", TIMEOUT)
            .expect("stderr must not fill a pipe");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"ok");
        assert!(out.stderr.is_empty());
    }

    #[test]
    fn stdin_is_not_inherited() {
        // `cat` copies stdin to stdout: with /dev/null it ends at once, with an
        // inherited terminal it would wait for input until the timeout.
        let out = command_output_timeout("/bin/cat", &[], TIMEOUT).expect("cat sees EOF");
        assert!(out.status.success());
        assert!(out.stdout.is_empty());
    }

    #[test]
    fn child_that_outlives_the_timeout_is_killed() {
        let pid_file =
            std::env::temp_dir().join(format!("macpow-timeout-test-{}.pid", std::process::id()));
        let pid_path = pid_file.to_str().expect("utf-8 temp dir");
        let started = Instant::now();
        // `exec` keeps the sleeper in the process that was spawned (and whose
        // pid was written), so killing the child is killing the sleeper.
        let out = command_output_timeout(
            "/bin/sh",
            &["-c", "echo $$ > \"$0\"; exec /bin/sleep 60", pid_path],
            Duration::from_secs(1),
        );
        let elapsed = started.elapsed();
        let pid = std::fs::read_to_string(&pid_file);
        let _ = std::fs::remove_file(&pid_file);

        assert!(out.is_none());
        assert!(
            elapsed < Duration::from_secs(30),
            "returned after {elapsed:?}"
        );
        let pid: libc::pid_t = pid.expect("child started").trim().parse().expect("a pid");
        // SAFETY: signal 0 delivers nothing, it only reports whether `pid`
        // names a process. A killed and reaped child no longer does.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "child {pid} is alive");
    }

    #[test]
    fn child_that_closes_stdout_and_lingers_still_times_out() {
        let started = Instant::now();
        let out = sh("exec >&-; exec /bin/sleep 60", Duration::from_millis(300));
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// A child that sleeps until it is signalled; killed and reaped on drop.
    struct Sleeper(Child);

    impl Sleeper {
        fn spawn() -> Self {
            let child = Command::new("/bin/sleep")
                .arg("600")
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn /bin/sleep");
            Self(child)
        }

        fn pid(&self) -> i32 {
            self.0.id() as i32
        }

        fn is_running(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn sigterm_reaches_only_the_process_that_was_meant() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = Sleeper::spawn();
        let pid = child.pid();
        let started = process_start_abstime(pid).expect("our own child is readable");
        assert_ne!(started, 0);

        // The pid is right but the start time is that of an earlier owner of
        // it: the process the caller saw is gone, and this one is left alone.
        assert_eq!(send_sigterm(pid, started - 1), Err(SignalError::Gone));
        assert!(
            child.is_running(),
            "a process that was not meant got the signal"
        );

        assert_eq!(send_sigterm(pid, started), Ok(()));
        let status = child.0.wait().expect("wait for the child");
        assert_eq!(status.signal(), Some(libc::SIGTERM));

        // Reaped: the pid names nothing, with or without a start time to check.
        assert_eq!(send_sigterm(pid, started), Err(SignalError::Gone));
        assert_eq!(send_sigterm(pid, 0), Err(SignalError::Gone));
    }

    /// A file in the temporary directory, removed on drop.
    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(tag: &str) -> Self {
            let name = format!("macpow-test-{tag}-{}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }

        fn path(&self) -> &str {
            self.0.to_str().expect("utf-8 temp dir")
        }

        fn read(&self) -> String {
            std::fs::read_to_string(&self.0).unwrap_or_default()
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn fed_command_gets_the_input_and_the_environment() {
        let out = TempFile::new("feed-out");
        // `$0` is the output file: stdin first, then the variable.
        let ok = feed_command_timeout(
            "/bin/sh",
            &[
                "-c",
                "cat > \"$0\"; printf '|%s' \"$LC_ALL\" >> \"$0\"",
                out.path(),
            ],
            &[("LC_ALL", "en_US.UTF-8")],
            "≈ 1.5 W — total".as_bytes(),
            TIMEOUT,
        );
        assert!(ok);
        assert_eq!(out.read(), "≈ 1.5 W — total|en_US.UTF-8");
    }

    #[test]
    fn fed_command_that_fails_or_hangs_is_reported_and_reaped() {
        assert!(!feed_command_timeout(
            "/bin/sh",
            &["-c", "cat >/dev/null; exit 3"],
            &[],
            b"x",
            TIMEOUT
        ));
        assert!(!feed_command_timeout(
            "/nonexistent/macpow-test-program",
            &[],
            &[],
            b"x",
            TIMEOUT
        ));

        // Reads its input and then never exits: given up on at the timeout.
        let pid_file = TempFile::new("feed-pid");
        let started = Instant::now();
        let ok = feed_command_timeout(
            "/bin/sh",
            &[
                "-c",
                "echo $$ > \"$0\"; cat >/dev/null; exec /bin/sleep 60",
                pid_file.path(),
            ],
            &[],
            b"x",
            Duration::from_millis(500),
        );
        assert!(!ok);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
        let pid: libc::pid_t = pid_file
            .read()
            .trim()
            .parse()
            .expect("the child wrote its pid");
        // SAFETY: signal 0 delivers nothing, it only reports whether `pid`
        // names a process. A killed and reaped child no longer does.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "child {pid} is alive");
    }

    #[test]
    fn sigterm_is_never_sent_to_init_or_to_process_groups() {
        // kill(0) and kill(-1) address every process of the group or user.
        for pid in [1, 0, -1, i32::MIN] {
            assert_eq!(
                send_sigterm(pid, 0),
                Err(SignalError::NotPermitted),
                "pid {pid}"
            );
        }
    }

    #[test]
    fn missing_program_is_none() {
        assert!(command_output_timeout("/nonexistent/macpow-test-program", &[], TIMEOUT).is_none());
    }
}
