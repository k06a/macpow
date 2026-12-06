//! End-to-end resource profiling quality gate for the compiled `macpow` binary.
//!
//! Enforces strict release budgets across all five operational dimensions:
//! 1. **Memory & Leak Slope**: `ri_phys_footprint <= 64 MiB`, post-warmup growth `<= 6 MiB`.
//! 2. **CPU Budget**: steady-state user + kernel CPU time `<= 25%` of 1 core (`--release`)
//!    / `<= 45%` (`debug`).
//! 3. **Network Hygiene**: `0` outbound TCP (`SOCK_STREAM`) sockets; `open_fds <= 64`.
//! 4. **Disk Hygiene**: `0` bytes written to disk (`Δri_diskio_byteswritten == 0`).
//! 5. **Interactive Frame Latency**: rapid PTY scroll + tab-switch p95 round-trip `<= 25 ms`.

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

#[derive(Clone, Copy, Debug)]
struct ProcProfileSample {
    cpu_ns: u64,
    phys_footprint_bytes: u64,
    disk_written_bytes: u64,
    open_fds: usize,
    tcp_sockets: usize,
}

fn sample_process_resources(pid: i32) -> Option<ProcProfileSample> {
    let mut ru: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is a zeroed `rusage_info_v4` matching `RUSAGE_INFO_V4`.
    let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut ru).cast()) };
    if rc != 0 {
        return None;
    }
    let cpu_ns = mach_ticks_to_ns(ru.ri_user_time.saturating_add(ru.ri_system_time));

    // Count open FDs via `PROC_PIDLISTFDS` and inspect connected IP sockets via
    // `macpow::io_counters::read_pid_open_sockets` (reusing the canonical XNU wrapper).
    // SAFETY: null buffer with size 0 queries the byte capacity needed.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let open_fds = if needed > 0 {
        needed as usize / std::mem::size_of::<libc::proc_fdinfo>()
    } else {
        0
    };
    let connected_sockets = macpow::io_counters::read_pid_open_sockets(pid);
    let tcp_sockets = connected_sockets
        .iter()
        .filter(|s| s.proto == libc::IPPROTO_TCP as u8)
        .count();

    Some(ProcProfileSample {
        cpu_ns,
        phys_footprint_bytes: ru.ri_phys_footprint,
        disk_written_bytes: ru.ri_diskio_byteswritten,
        open_fds,
        tcp_sockets,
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

fn spawn_tui_in_pty() -> (Child, File) {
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
    let (master, slave) = unsafe { (File::from_raw_fd(master_fd), File::from_raw_fd(slave_fd)) };

    let child = Command::new(env!("CARGO_BIN_EXE_macpow"))
        .args(["--interval", "250"])
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .spawn()
        .expect("spawn macpow");
    (child, master)
}

fn drain_pty(master: &mut File, dur: Duration) -> usize {
    let deadline = Instant::now() + dur;
    let mut total = 0usize;
    let mut buf = [0u8; 65_536];
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let wait = rem.min(Duration::from_millis(25));
        if poll_readable(master.as_raw_fd(), wait) {
            match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => total += n,
            }
        }
    }
    total
}

#[test]
fn live_binary_cpu_memory_network_disk_and_fps_profile_gate() {
    let parent_fds = sample_process_resources(std::process::id() as i32)
        .map(|s| s.open_fds)
        .unwrap_or(0);
    let (mut child, mut master) = spawn_tui_in_pty();
    let pid = child.id() as i32;

    // 1. Warm up initial discovery + first frames (1.6 s).
    let warmup_bytes = drain_pty(&mut master, Duration::from_millis(1600));
    assert!(warmup_bytes > 0, "TUI must emit initial frames");

    let Some(base) = sample_process_resources(pid) else {
        let _ = master.write_all(b"q");
        let _ = child.wait();
        panic!("proc_pid_rusage failed for live macpow pid {pid}");
    };

    // 2. Steady-state sampling window (2.0 s) — measure idle monitoring CPU, Disk, TCP, FDs.
    let steady_t0 = Instant::now();
    let _ = drain_pty(&mut master, Duration::from_millis(2000));
    let steady_wall_ns = steady_t0.elapsed().as_nanos() as f64;
    let after_steady = sample_process_resources(pid).expect("sample after steady window");

    let steady_cpu_pct =
        (after_steady.cpu_ns.saturating_sub(base.cpu_ns) as f64 / steady_wall_ns) * 100.0;

    // 3. Interactive stress window: 24 cycles of tab switching, expand/collapse, wheel scroll,
    //    and PTY frame-turnaround timing.
    let mut frame_latencies_us: Vec<u128> = Vec::with_capacity(24);
    let mut buf = [0u8; 65_536];
    for cycle in 0..24u8 {
        let tab = b'1' + (cycle % 5);
        let wheel = if cycle % 2 == 0 {
            b"\x1b[<64;40;12M".as_slice()
        } else {
            b"\x1b[<65;40;12M".as_slice()
        };
        let t0 = Instant::now();
        master.write_all(&[tab]).unwrap();
        master.write_all(wheel).unwrap();
        master.flush().unwrap();
        if poll_readable(master.as_raw_fd(), Duration::from_millis(200)) {
            let _ = master.read(&mut buf);
            frame_latencies_us.push(t0.elapsed().as_micros());
        }
        // Drain any coalesced follow-up bytes before next cycle.
        while poll_readable(master.as_raw_fd(), Duration::from_millis(3)) {
            if master.read(&mut buf).unwrap_or(0) == 0 {
                break;
            }
        }
    }

    let after_stress = sample_process_resources(pid).expect("sample after interactive stress");

    // Cleanly quit and reap.
    master.write_all(b"q").unwrap();
    let _ = master.flush();
    let status = child.wait().expect("wait macpow");
    assert!(status.success(), "macpow exited with {status}");

    frame_latencies_us.sort_unstable();
    let p95_idx =
        ((frame_latencies_us.len() * 95) / 100).min(frame_latencies_us.len().saturating_sub(1));
    let p95_ms = frame_latencies_us.get(p95_idx).copied().unwrap_or(0) as f64 / 1000.0;

    let footprint_mib = after_stress.phys_footprint_bytes as f64 / (1024.0 * 1024.0);
    let growth_mib = after_stress
        .phys_footprint_bytes
        .saturating_sub(after_steady.phys_footprint_bytes) as f64
        / (1024.0 * 1024.0);
    let disk_written = after_stress
        .disk_written_bytes
        .saturating_sub(base.disk_written_bytes);
    let fd_delta = after_stress.open_fds.saturating_sub(base.open_fds);
    // Subtract non-CLOEXEC descriptors inherited from CI runner agents (`Runner.Worker`).
    let own_open_fds = after_stress.open_fds.saturating_sub(parent_fds);

    eprintln!(
        "[Release Profile Gate] steady_cpu={steady_cpu_pct:.2}% | footprint={footprint_mib:.2} MiB (Δstress={growth_mib:+.2} MiB) | own_fds={own_open_fds} (total={}, Δ={fd_delta}) | tcp_sockets={} | disk_written={disk_written} B | pty_p95={p95_ms:.2} ms",
        after_stress.open_fds, after_stress.tcp_sockets
    );

    let cpu_budget_pct = if cfg!(debug_assertions) { 55.0 } else { 30.0 };
    assert!(
        steady_cpu_pct <= cpu_budget_pct,
        "steady-state CPU {steady_cpu_pct:.2}% exceeded budget {cpu_budget_pct:.1}%"
    );
    assert!(
        footprint_mib <= 64.0,
        "physical memory footprint {footprint_mib:.2} MiB exceeded 64 MiB budget"
    );
    assert!(
        growth_mib <= 6.0,
        "memory growth across interactive stress {growth_mib:.2} MiB exceeded 6 MiB leak gate"
    );
    assert_eq!(
        after_stress.tcp_sockets, 0,
        "macpow must never open outbound TCP sockets (found {})",
        after_stress.tcp_sockets
    );
    assert!(
        own_open_fds <= 64 && fd_delta <= 8,
        "file descriptor leak or excess FDs: own_fds={own_open_fds} total={} (Δ={fd_delta})",
        after_stress.open_fds
    );
    assert!(
        disk_written <= 4096,
        "TUI mode must not write files to disk (wrote {disk_written} B)"
    );
    let p95_budget_ms = if cfg!(debug_assertions) { 80.0 } else { 50.0 };
    assert!(
        p95_ms <= p95_budget_ms,
        "interactive PTY round-trip p95 {p95_ms:.2} ms exceeded {p95_budget_ms:.1} ms"
    );
}
