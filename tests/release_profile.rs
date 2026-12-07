//! End-to-end resource gate for the compiled `macpow` binary: the TUI runs in
//! a pseudo-terminal and is measured from outside while it idles and while it
//! is driven with keys and mouse-wheel events.
//!
//! What is enforced, and where (ARCHITECTURE.md section 4 carries the same
//! numbers; `Budgets::for_this_run` is the one place they are defined):
//!
//! | Budget                               | local machine | hosted CI runner |
//! |--------------------------------------|---------------|------------------|
//! | steady-state CPU, share of one core  | 30 %          | 30 %             |
//! | physical footprint                   | 64 MiB        | 64 MiB           |
//! | footprint growth under input         | 6 MiB         | 6 MiB            |
//! | TCP sockets at any sample            | 0             | 0                |
//! | open descriptors of its own          | 64            | 64               |
//! | descriptors gained under input       | 8             | 8                |
//! | bytes written to disk                | 0             | 4096             |
//! | PTY round trip, p95                  | 25 ms         | 50 ms            |
//!
//! A hosted runner is a shared virtual machine: its scheduling jitter and the
//! writes its system libraries make on behalf of any process are not macpow's,
//! so the two budgets they disturb are looser there (`CI` is set). A debug
//! build is not what ships; it gets the CPU and latency margins listed in
//! `Budgets::for_this_run`.

// The `macpow` binary exists only with the `cli` feature; see tests/cli.rs.
#![cfg(feature = "cli")]

use macpow::io_counters::{read_pid_open_sockets, PROTO_TCP};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

fn mach_ticks_to_ns(ticks: u64) -> u64 {
    let mut tb = MachTimebaseInfo { numer: 1, denom: 1 };
    // SAFETY: `tb` is a valid aligned `MachTimebaseInfo` out-pointer.
    let rc = unsafe { mach_timebase_info(&raw mut tb) };
    if rc != 0 || tb.denom == 0 {
        return ticks;
    }
    ((ticks as u128 * tb.numer as u128) / tb.denom as u128) as u64
}

/// The limits one run is held to.
struct Budgets {
    cpu_pct: f64,
    footprint_mib: f64,
    growth_mib: f64,
    own_fds: usize,
    fd_growth: usize,
    disk_bytes: u64,
    pty_p95_ms: f64,
}

impl Budgets {
    fn for_this_run() -> Self {
        let hosted = std::env::var_os("CI").is_some();
        let debug = cfg!(debug_assertions);
        Self {
            cpu_pct: if debug { 55.0 } else { 30.0 },
            footprint_mib: 64.0,
            growth_mib: 6.0,
            own_fds: 64,
            fd_growth: 8,
            disk_bytes: if hosted { 4096 } else { 0 },
            pty_p95_ms: match (debug, hosted) {
                (true, _) => 80.0,
                (false, true) => 50.0,
                (false, false) => 25.0,
            },
        }
    }
}

/// The open file descriptors of `pid`, as the kernel lists them.
///
/// The list is read into a real buffer and its entries are counted. Asking
/// with a null buffer does not count anything: it returns the size of buffer
/// to bring, which is the capacity of the descriptor table plus slack (45
/// entries for a process with 5 descriptors open).
fn open_fds(pid: i32) -> Vec<libc::proc_fdinfo> {
    let entry = std::mem::size_of::<libc::proc_fdinfo>();
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0,
        };
        4096
    ];
    // SAFETY: the buffer holds `fds.len()` entries and that size is passed.
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            (fds.len() * entry) as libc::c_int,
        )
    };
    let count = usize::try_from(bytes).unwrap_or(0) / entry;
    assert!(
        count < fds.len(),
        "descriptor list of pid {pid} was cut off"
    );
    fds.truncate(count);
    fds
}

/// How many descriptors of this (the test) process a child started now will
/// inherit besides stdin, stdout and stderr: those above 2 without
/// close-on-exec. Rust opens its own files close-on-exec, so on a developer's
/// machine this is 0; the agent of a CI runner hands descriptors of its own
/// down to every process it starts, and they are not macpow's.
fn inheritable_fds() -> usize {
    open_fds(std::process::id() as i32)
        .iter()
        .filter(|fd| fd.proc_fd > 2)
        .filter(|fd| {
            // SAFETY: F_GETFD only reads the flags of a descriptor number.
            let flags = unsafe { libc::fcntl(fd.proc_fd, libc::F_GETFD) };
            flags >= 0 && flags & libc::FD_CLOEXEC == 0
        })
        .count()
}

/// Connected TCP sockets of `pid`, as macpow's own scanner sees them.
fn tcp_sockets(pid: i32) -> usize {
    read_pid_open_sockets(pid)
        .iter()
        .filter(|socket| socket.proto == PROTO_TCP)
        .count()
}

#[derive(Clone, Copy, Debug)]
struct ProcProfileSample {
    cpu_ns: u64,
    phys_footprint_bytes: u64,
    disk_written_bytes: u64,
    open_fds: usize,
    tcp_sockets: usize,
}

fn sample_process_resources(pid: i32) -> Option<ProcProfileSample> {
    // SAFETY: an all-zero `rusage_info_v4` is a valid value of that C struct.
    let mut ru: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is a writable `rusage_info_v4`, the buffer of `RUSAGE_INFO_V4`.
    let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut ru).cast()) };
    if rc != 0 {
        return None;
    }
    Some(ProcProfileSample {
        cpu_ns: mach_ticks_to_ns(ru.ri_user_time.saturating_add(ru.ri_system_time)),
        phys_footprint_bytes: ru.ri_phys_footprint,
        disk_written_bytes: ru.ri_diskio_byteswritten,
        open_fds: open_fds(pid).len(),
        tcp_sockets: tcp_sockets(pid),
    })
}

fn poll_readable(fd: i32, timeout: Duration) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` is a single valid `pollfd` on stack.
    unsafe { libc::poll(&mut pfd, 1, timeout.as_millis() as libc::c_int) > 0 }
}

/// The TUI under test. Killed and reaped on drop, so that a failing assertion
/// cannot leave it running.
struct Tui {
    child: Child,
    master: File,
    /// Descriptors the child inherited from this process besides 0, 1 and 2.
    inherited_fds: usize,
}

impl Tui {
    fn spawn() -> Self {
        let mut master_fd = 0;
        let mut slave_fd = 0;
        let mut ws = libc::winsize {
            ws_row: 48,
            ws_col: 136,
            ws_xpixel: 1948,
            ws_ypixel: 1716,
        };
        // SAFETY: `openpty` initializes `master_fd` and `slave_fd` with `ws` geometry.
        let rc = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        for fd in [master_fd, slave_fd] {
            // SAFETY: `fd` was just returned by `openpty`.
            let flags_rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(flags_rc, 0);
        }
        // SAFETY: sole owners of `master_fd` and `slave_fd`.
        let (master, slave) =
            unsafe { (File::from_raw_fd(master_fd), File::from_raw_fd(slave_fd)) };

        // Counted after the terminal is set up and immediately before the
        // child starts: both of its ends are close-on-exec by now.
        let inherited_fds = inheritable_fds();
        let child = Command::new(env!("CARGO_BIN_EXE_macpow"))
            .args(["--interval", "250"])
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("spawn macpow");
        Self {
            child,
            master,
            inherited_fds,
        }
    }

    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    fn sample(&self) -> ProcProfileSample {
        sample_process_resources(self.pid()).expect("proc_pid_rusage of the live macpow")
    }

    /// Reads and discards what the TUI draws for `dur`; returns the byte count.
    fn drain(&mut self, dur: Duration) -> usize {
        let deadline = Instant::now() + dur;
        let mut total = 0usize;
        let mut buf = [0u8; 65_536];
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let wait = rem.min(Duration::from_millis(25));
            if poll_readable(self.master.as_raw_fd(), wait) {
                match self.master.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => total += n,
                }
            }
        }
        total
    }

    /// Asks the TUI to quit and waits for it, for at most `limit`.
    fn quit(mut self, limit: Duration) -> std::process::ExitStatus {
        self.master.write_all(b"q").unwrap();
        let _ = self.master.flush();
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "macpow was still running {limit:?} after `q`"
            );
            // Keep the terminal drained: a TUI blocked on a full PTY cannot quit.
            self.drain(Duration::from_millis(20));
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The two tests of this file must not run at the same time: one counts the
/// descriptors of this process, and the other opens some (a pseudo-terminal,
/// the pipes of a child) while it starts the TUI.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The gates below count sockets and descriptors with the helpers above. A
/// counter that cannot see what it counts passes every build, so each is
/// first shown something to find in this very process.
#[test]
fn the_counters_of_the_gate_see_what_they_count() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let own_pid = std::process::id() as i32;

    // A connected pair: a listening socket has no remote end and is not what
    // the scanner reports.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (accepted, _) = listener.accept().unwrap();
    assert!(
        tcp_sockets(own_pid) >= 2,
        "both ends of a TCP connection are open in this process; counted {}",
        tcp_sockets(own_pid)
    );

    let before = open_fds(own_pid).len();
    assert!(before >= 6, "0, 1, 2 and three sockets are open: {before}");
    drop((client, accepted, listener));
    let after = open_fds(own_pid).len();
    assert_eq!(after + 3, before, "closing three sockets is three fewer");
}

#[test]
fn live_binary_cpu_memory_network_disk_and_fps_profile_gate() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let budgets = Budgets::for_this_run();
    let mut tui = Tui::spawn();
    let inherited_fds = tui.inherited_fds;

    // 1. Warm up initial discovery + first frames (1.6 s).
    let warmup_bytes = tui.drain(Duration::from_millis(1600));
    assert!(warmup_bytes > 0, "TUI must emit initial frames");
    let base = tui.sample();

    // 2. Steady-state window (2.0 s): idle monitoring CPU.
    let steady_t0 = Instant::now();
    let _ = tui.drain(Duration::from_millis(2000));
    let steady_wall_ns = steady_t0.elapsed().as_nanos() as f64;
    let after_steady = tui.sample();
    let steady_cpu_pct =
        (after_steady.cpu_ns.saturating_sub(base.cpu_ns) as f64 / steady_wall_ns) * 100.0;

    // 3. Interactive stress: 24 cycles of tab switch + wheel scroll, each timed
    //    from the write of the input to the first byte of the redraw.
    const CYCLES: usize = 24;
    const NO_ANSWER: Duration = Duration::from_millis(200);
    let mut frame_latencies_us: Vec<u128> = Vec::with_capacity(CYCLES);
    let mut tcp_sockets_seen = base.tcp_sockets.max(after_steady.tcp_sockets);
    let mut buf = [0u8; 65_536];
    for cycle in 0..CYCLES {
        let tab = b'1' + (cycle % 5) as u8;
        let wheel = if cycle % 2 == 0 {
            b"\x1b[<64;40;12M".as_slice()
        } else {
            b"\x1b[<65;40;12M".as_slice()
        };
        let t0 = Instant::now();
        tui.master.write_all(&[tab]).unwrap();
        tui.master.write_all(wheel).unwrap();
        tui.master.flush().unwrap();
        if poll_readable(tui.master.as_raw_fd(), NO_ANSWER) {
            let _ = tui.master.read(&mut buf);
            frame_latencies_us.push(t0.elapsed().as_micros());
        } else {
            // No redraw in time is the slowest answer there is. Leaving it out
            // would improve the percentile with every frame that hangs.
            frame_latencies_us.push(NO_ANSWER.as_micros());
        }
        // Drain any coalesced follow-up bytes before next cycle.
        while poll_readable(tui.master.as_raw_fd(), Duration::from_millis(3)) {
            if tui.master.read(&mut buf).unwrap_or(0) == 0 {
                break;
            }
        }
        // A connection may live for less than the whole run: look every cycle.
        tcp_sockets_seen = tcp_sockets_seen.max(tcp_sockets(tui.pid()));
    }

    let after_stress = tui.sample();
    tcp_sockets_seen = tcp_sockets_seen.max(after_stress.tcp_sockets);

    let status = tui.quit(Duration::from_secs(30));
    assert!(status.success(), "macpow exited with {status}");

    assert_eq!(frame_latencies_us.len(), CYCLES, "one latency per cycle");
    frame_latencies_us.sort_unstable();
    let p95_idx = (CYCLES * 95) / 100;
    let p95_ms = frame_latencies_us[p95_idx] as f64 / 1000.0;

    let footprint_mib = after_stress.phys_footprint_bytes as f64 / (1024.0 * 1024.0);
    let growth_mib = after_stress
        .phys_footprint_bytes
        .saturating_sub(after_steady.phys_footprint_bytes) as f64
        / (1024.0 * 1024.0);
    let disk_written = after_stress
        .disk_written_bytes
        .saturating_sub(base.disk_written_bytes);
    let fd_growth = after_stress.open_fds.saturating_sub(base.open_fds);
    // What the child opened itself: everything but what it was handed.
    let own_fds = after_stress.open_fds.saturating_sub(inherited_fds);

    eprintln!(
        "[Release Profile Gate] steady_cpu={steady_cpu_pct:.2}% | footprint={footprint_mib:.2} MiB (Δstress={growth_mib:+.2} MiB) | own_fds={own_fds} (total={}, inherited={inherited_fds}, Δ={fd_growth}) | tcp_sockets={tcp_sockets_seen} | disk_written={disk_written} B | pty_p95={p95_ms:.2} ms",
        after_stress.open_fds
    );

    assert!(
        steady_cpu_pct <= budgets.cpu_pct,
        "steady-state CPU {steady_cpu_pct:.2}% exceeded budget {:.1}%",
        budgets.cpu_pct
    );
    assert!(
        footprint_mib <= budgets.footprint_mib,
        "physical memory footprint {footprint_mib:.2} MiB exceeded {:.0} MiB budget",
        budgets.footprint_mib
    );
    assert!(
        growth_mib <= budgets.growth_mib,
        "memory growth across interactive stress {growth_mib:.2} MiB exceeded {:.0} MiB leak gate",
        budgets.growth_mib
    );
    assert_eq!(
        tcp_sockets_seen, 0,
        "macpow must never open TCP sockets (found {tcp_sockets_seen})"
    );
    assert!(
        after_stress.open_fds >= 3,
        "a running TUI holds at least its terminal: counted {}",
        after_stress.open_fds
    );
    assert!(
        own_fds <= budgets.own_fds && fd_growth <= budgets.fd_growth,
        "file descriptor leak or excess FDs: own_fds={own_fds} total={} inherited={inherited_fds} (Δ={fd_growth})",
        after_stress.open_fds
    );
    assert!(
        disk_written <= budgets.disk_bytes,
        "TUI mode must not write to disk (wrote {disk_written} B, budget {} B)",
        budgets.disk_bytes
    );
    assert!(
        p95_ms <= budgets.pty_p95_ms,
        "interactive PTY round-trip p95 {p95_ms:.2} ms exceeded {:.1} ms",
        budgets.pty_p95_ms
    );
}
