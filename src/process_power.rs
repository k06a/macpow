//! Per-process power.
//!
//! The kernel keeps a cumulative energy counter for every process
//! (`proc_pid_rusage`). [`read_all_process_energy`] reads those counters and
//! [`ProcessTracker`] turns successive readings into power and session energy.

use crate::io_counters::{
    extract_host_hints_from_args, DnsResolver, FastSocketTuple, ProcSocketSample, OTHER_HOSTS_LABEL,
};
use crate::types::{NetEndpoint, ProcessPower};
use libc::c_int;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

// ── Kernel counters ──────────────────────────────────────────────────────────

/// `struct rusage_info_v6` from `<sys/resource.h>`, field for field.
///
/// `rusage_info_v4` is a strict prefix of it (everything up to and including
/// `ri_runnable_time`, 296 bytes), so one buffer serves both flavors.
// Most fields are never read; they are here to keep the layout exact.
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RusageInfoV6 {
    ri_uuid: [u8; 16],
    ri_user_time: u64,
    ri_system_time: u64,
    ri_pkg_idle_wkups: u64,
    ri_interrupt_wkups: u64,
    ri_pageins: u64,
    ri_wired_size: u64,
    ri_resident_size: u64,
    ri_phys_footprint: u64,
    ri_proc_start_abstime: u64,
    ri_proc_exit_abstime: u64,
    ri_child_user_time: u64,
    ri_child_system_time: u64,
    ri_child_pkg_idle_wkups: u64,
    ri_child_interrupt_wkups: u64,
    ri_child_pageins: u64,
    ri_child_elapsed_abstime: u64,
    ri_diskio_bytesread: u64,
    ri_diskio_byteswritten: u64,
    ri_cpu_time_qos_default: u64,
    ri_cpu_time_qos_maintenance: u64,
    ri_cpu_time_qos_background: u64,
    ri_cpu_time_qos_utility: u64,
    ri_cpu_time_qos_legacy: u64,
    ri_cpu_time_qos_user_initiated: u64,
    ri_cpu_time_qos_user_interactive: u64,
    ri_billed_system_time: u64,
    ri_serviced_system_time: u64,
    ri_logical_writes: u64,
    ri_lifetime_max_phys_footprint: u64,
    ri_instructions: u64,
    ri_cycles: u64,
    ri_billed_energy: u64,
    ri_serviced_energy: u64,
    ri_interval_max_phys_footprint: u64,
    ri_runnable_time: u64,
    // ── end of rusage_info_v4 ──
    ri_flags: u64,
    // ── end of rusage_info_v5 ──
    ri_user_ptime: u64,
    ri_system_ptime: u64,
    ri_pinstructions: u64,
    ri_pcycles: u64,
    ri_energy_nj: u64,
    ri_penergy_nj: u64,
    ri_secure_time_in_system: u64,
    ri_secure_ptime_in_system: u64,
    ri_neural_footprint: u64,
    ri_lifetime_max_neural_footprint: u64,
    ri_interval_max_neural_footprint: u64,
    ri_conclave_footprint: u64,
    ri_page_wait_time_mach: u64,
    ri_page_cache_hits: u64,
    ri_reserved: [u64; 6],
}

const RUSAGE_INFO_V4: c_int = 4;
const RUSAGE_INFO_V6: c_int = 6;

impl RusageInfoV6 {
    /// Cumulative energy of the process in nanojoules, as far as `flavor` can tell.
    ///
    /// V6 has the process's own CPU energy (`ri_energy_nj`). V4 only has
    /// `ri_billed_energy`, which no longer advances for a CPU-bound process on
    /// macOS 27, so it is used only where the kernel has nothing better.
    fn energy_nj(&self, flavor: c_int) -> u64 {
        if flavor == RUSAGE_INFO_V6 {
            self.ri_energy_nj
        } else {
            self.ri_billed_energy
        }
    }

    fn penergy_nj(&self, flavor: c_int) -> u64 {
        if flavor == RUSAGE_INFO_V6 {
            self.ri_penergy_nj.min(self.ri_energy_nj)
        } else {
            0
        }
    }

    /// CPU time of the process itself, in Mach ticks.
    ///
    /// `ri_child_user_time` and `ri_child_system_time` are left out on
    /// purpose. They are not the time of running children: the kernel adds a
    /// child's whole lifetime to its parent in one step, when the child is
    /// reaped (measured: a child that burned 435 ms showed 0 ms in its parent
    /// until `wait()`, then 435 ms at once). A child that was alive during a
    /// scan has already been counted through its own entry, so adding it
    /// again made the processes look busier than the cores were, which took
    /// that much away from the share left for processes we cannot read.
    fn own_cpu_ticks(&self) -> u64 {
        self.ri_user_time.saturating_add(self.ri_system_time)
    }
}

/// Reads one process's counters. `None` for a process we may not inspect
/// (another user's: EPERM) or that has just exited (ESRCH).
fn read_rusage(pid: i32, flavor: c_int) -> Option<RusageInfoV6> {
    let mut info = RusageInfoV6::default();
    // SAFETY: `info` is a live, writable buffer the size of `rusage_info_v6`
    // (asserted in the tests below). The kernel writes exactly the struct of
    // the requested flavor, or nothing if it rejects the flavor, and we only
    // request V6 or V4, whose struct is a prefix of V6. Every field is a plain
    // integer, so any bytes are valid.
    let rc = unsafe { libc::proc_pid_rusage(pid, flavor, (&raw mut info).cast()) };
    (rc == 0).then_some(info)
}

/// The rusage flavor to ask this kernel for: V6 where it has it, else V4.
///
/// Decided once so that a process is never measured by one counter on one
/// scan and by a different counter on the next.
fn rusage_flavor() -> c_int {
    static FLAVOR: OnceLock<c_int> = OnceLock::new();
    *FLAVOR.get_or_init(|| {
        // Our own pid always exists and is always readable, so a failure here
        // can only mean that the kernel rejects the flavor (EINVAL).
        let own_pid = std::process::id() as i32;
        if read_rusage(own_pid, RUSAGE_INFO_V6).is_some() {
            RUSAGE_INFO_V6
        } else {
            RUSAGE_INFO_V4
        }
    })
}

fn process_name(pid: i32) -> String {
    // proc_name refuses buffers shorter than 2 * MAXCOMLEN (32 bytes).
    let mut buf = [0u8; 64];
    // SAFETY: `buf` is writable for the length we pass; proc_name copies at
    // most 32 bytes into it and returns the name's length (0 on error).
    let len = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    let len = usize::try_from(len).unwrap_or(0).min(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

extern "C" {
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

fn read_ppid_rpid_and_name(pid: i32) -> (i32, i32, String) {
    // SAFETY: `proc_bsdinfo` is a plain C struct of integers and byte
    // arrays; all zeros is a valid value of it.
    let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: `bsd` is the struct `PROC_PIDTBSDINFO` fills and `size` is its
    // size; the kernel writes at most that. The result is used only if the
    // whole struct was written (`got == size`).
    let got =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut bsd).cast(), size) };
    if got == size {
        let cstr_slice = |bytes: &[libc::c_char]| -> String {
            let raw: Vec<u8> = bytes
                .iter()
                .copied()
                .take_while(|&b| b != 0)
                .map(|b| b as u8)
                .collect();
            String::from_utf8_lossy(&raw).into_owned()
        };
        let mut name = cstr_slice(&bsd.pbi_name);
        if name.is_empty() {
            name = cstr_slice(&bsd.pbi_comm);
        }
        if name.is_empty() {
            name = process_name(pid);
        }
        let raw_ppid = i32::try_from(bsd.pbi_ppid).unwrap_or(0);
        let mut ppid = raw_ppid;
        let mut rpid = 0i32;
        if raw_ppid <= 1 || is_session_boundary(&name) {
            // Query XNU's responsibility PID when:
            // 1) `raw_ppid <= 1`: XPC services launched by `launchd` on behalf of a host app
            //    (`Safari`, `Notion`, `LegacyImporterHost`, etc.).
            // 2) `is_session_boundary(&name)`: login shells (`-zsh`) whose immediate parent is
            //    a root-owned `login` (`uid = 0`, unreadable without sudo), allowing the shell
            //    itself to fold into `Terminal` / `Zed` / `Cursor` while CLI commands spawned
            //    inside the shell keep `raw_ppid = zsh` and remain independent at top level.
            // SAFETY: takes a pid and returns a pid (or an error value);
            // it reads no memory of ours.
            let r = unsafe { responsibility_get_pid_responsible_for_pid(pid) };
            if r > 1 && r != pid {
                rpid = r;
                if raw_ppid <= 1 {
                    ppid = r;
                }
            }
        }
        return (ppid, rpid, name);
    }
    (0, 0, process_name(pid))
}

/// Interactive shells and session multiplexers: commands spawned beneath them
/// are independent user jobs rather than helper children of the shell/terminal.
pub fn is_session_boundary(name: &str) -> bool {
    let base = name.trim().trim_start_matches('-');
    let bin = base.rsplit('/').next().unwrap_or(base);
    matches!(
        bin,
        "zsh"
            | "bash"
            | "fish"
            | "sh"
            | "dash"
            | "ksh"
            | "tcsh"
            | "csh"
            | "nu"
            | "pwsh"
            | "elvish"
            | "xonsh"
            | "login"
            | "sshd"
            | "tmux"
            | "screen"
            | "script"
            | "sudo"
            | "su"
    )
}

/// Whether `head`, the part of an `argv[0]` before `": "`, is the name of the
/// process itself, so that what follows is a role the process gave itself.
/// A version tag is allowed after the name (`tsserver[6.0.3]: syntax`), and a
/// name the kernel cut off at 31 bytes matches the title it is the start of.
fn is_own_title_head(proc_name: &str, head: &str) -> bool {
    let head = head.split('[').next().unwrap_or(head).trim();
    !head.is_empty()
        && !proc_name.is_empty()
        && (head == proc_name || (proc_name.len() >= 31 && head.starts_with(proc_name)))
}

/// Extracts a concise human-readable role, workspace, or script tag from a
/// process's `argv` slice (obtained via `sysctl(KERN_PROCARGS2)`).
pub fn parse_procargs_context(proc_name: &str, args: &[String]) -> String {
    let sanitize = |s: &str| -> String {
        let cleaned: String = s.chars().filter(|c| !c.is_control()).collect();
        let trimmed = cleaned.trim();
        if trimmed.chars().count() <= 38 {
            trimmed.to_string()
        } else {
            let head: String = trimmed.chars().take(37).collect();
            format!("{head}…")
        }
    };

    if let Some(a0) = args.first() {
        // Electron / Cursor / VS Code inline argv[0] label, e.g.:
        // "Cursor Helper (Plugin): extension-host (user) macpow [4-5]"
        // "Cursor Helper: fileWatcher [4:bfedb...]"
        //
        // Only a title of the form "<this process>: <role>" is one. Any other
        // argv[0] with ": " in it is a command line or a path, and what
        // follows the colon is not a role: `npm exec` titles itself with its
        // whole command line, where the text after ": " was the value of an
        // `Authorization` header (seen on the machine this was written on).
        if let Some((_, rhs)) = a0
            .split_once(": ")
            .filter(|(head, _)| is_own_title_head(proc_name, head))
        {
            let clean_rhs = rhs.split(" [").next().unwrap_or(rhs).trim();
            if let Some(rest) = clean_rhs.strip_prefix("extension-host") {
                let rest = rest.trim();
                if let Some((kind, ws)) = rest.split_once(") ") {
                    let kind = kind.trim_start_matches('(').trim();
                    let ws = ws.trim();
                    if !ws.is_empty() {
                        return if kind == "user" || kind.is_empty() {
                            sanitize(ws)
                        } else {
                            sanitize(&format!("{ws} · {kind}"))
                        };
                    }
                }
                return sanitize("ext-host");
            }
            if !clean_rhs.is_empty() {
                return sanitize(clean_rhs);
            }
        }
    }

    // Detached `cursor-agent` worker flags (`--worker-dir /path/to/workspace`)
    for pair in args.windows(2) {
        if pair[0] == "--worker-dir" {
            let ws = pair[1]
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(&pair[1]);
            if !ws.is_empty() {
                return sanitize(ws);
            }
        }
    }

    // Chromium / Electron flags & extension language-server paths in argv[1..]
    let mut is_extension = false;
    let mut proc_type: Option<&str> = None;
    for arg in args.iter().skip(1) {
        if arg.contains("ptype=crashpad-handler") {
            return "Crashpad".into();
        }
        if let Some(sub) = arg.strip_prefix("--utility-sub-type=") {
            return match sub {
                s if s.contains("NetworkService") => "Network".into(),
                s if s.contains("AudioService") => "Audio".into(),
                s if s.contains("VideoCapture") => "Camera/Video".into(),
                s if s.contains("StorageService") => "Storage".into(),
                s if s.contains("NodeService") => "Node Worker".into(),
                other => sanitize(other.rsplit('.').next().unwrap_or(other)),
            };
        }
        if arg == "--extension-process" {
            is_extension = true;
        } else if let Some(t) = arg.strip_prefix("--type=") {
            proc_type = Some(t);
        } else if let Some((_, after)) = arg.split_once("/extensions/") {
            let raw_ext = after.split('/').next().unwrap_or("");
            if !raw_ext.is_empty() && raw_ext != "node_modules" {
                let no_pub = raw_ext
                    .split_once('.')
                    .map(|(_, rest)| rest)
                    .unwrap_or(raw_ext);
                let clean_ext = trim_semver_tail(no_pub);
                return sanitize(clean_ext);
            }
            if let Some((_, nm)) = after.split_once("node_modules/") {
                let pkg = nm.split('/').next().unwrap_or("");
                if !pkg.is_empty() {
                    return sanitize(pkg);
                }
            }
        }
    }
    if is_extension {
        return "Extension".into();
    }
    if let Some(t) = proc_type {
        return match t {
            "gpu-process" => "GPU".into(),
            "renderer" => String::new(),
            "crashpad-handler" => "Crashpad".into(),
            other => sanitize(other),
        };
    }

    // CLI & developer runtimes (`rustc`, `cargo`, `node`, `python`, etc.)
    let bin = proc_name.rsplit('/').next().unwrap_or(proc_name);
    if bin == "rustc" {
        for pair in args.windows(2) {
            if pair[0] == "--crate-name" {
                return sanitize(&pair[1]);
            }
        }
    } else if bin == "cargo" {
        let sub: Vec<&str> = args
            .iter()
            .skip(1)
            .filter(|a| !a.starts_with('/') && !a.contains('/'))
            .take(2)
            .map(String::as_str)
            .collect();
        if !sub.is_empty() {
            return sanitize(&sub.join(" "));
        }
    } else if matches!(
        bin,
        "node"
            | "bun"
            | "deno"
            | "python"
            | "python3"
            | "Python"
            | "ruby"
            | "go"
            | "ffmpeg"
            | "ssh"
    ) {
        if let Some(target) = args.iter().skip(1).find(|a| !a.starts_with('-')) {
            if let Some((before_nm, after_nm)) = target.split_once("/node_modules/") {
                let proj = before_nm.rsplit('/').next().unwrap_or("");
                let tool = after_nm.rsplit('/').next().unwrap_or("");
                if !proj.is_empty() && !tool.is_empty() {
                    return sanitize(&format!("{proj} · {tool}"));
                }
            }
            let base = target.rsplit('/').next().unwrap_or(target);
            if matches!(
                base,
                "index.js" | "main.js" | "cli.js" | "server.js" | "worker.js" | "bootstrap-fork.js"
            ) {
                let parts: Vec<&str> = target
                    .split('/')
                    .filter(|s| {
                        !s.is_empty()
                            && *s != base
                            && !matches!(*s, "dist" | "build" | "out" | "lib" | "src" | "bin")
                    })
                    .collect();
                if let Some(&parent) = parts.last() {
                    return sanitize(parent);
                }
            }
            if !base.is_empty() && base != bin {
                return sanitize(base);
            }
        }
    }

    String::new()
}

pub fn is_system_pool_path(path: &str) -> bool {
    if path.contains("/System/Applications/") {
        return false;
    }
    path.starts_with("/System/Library/")
        || path.starts_with("/System/Volumes/Preboot/Cryptexes/")
        || path.starts_with("/System/iOSSupport/")
        || path.starts_with("/Library/Apple/")
        || path.starts_with("/Library/Developer/")
        || path.starts_with("/usr/libexec/")
        || path.starts_with("/usr/sbin/")
}

/// Extracts `(outer_bundle_path, bundle_display_name, is_main_bundle_binary)`
/// from an executable path when it resides inside an `.app` bundle (excluding
/// transient Sparkle/cache staging folders).
pub fn extract_outer_app_bundle(exec_path: &str) -> Option<(String, String, bool)> {
    if exec_path.contains("/Library/Caches/") {
        return None;
    }
    let idx = exec_path.find(".app/")?;
    let app_end = idx + 4;
    let bundle_path = &exec_path[..app_end];
    let stem = bundle_path.rsplit('/').next()?.strip_suffix(".app")?;
    if stem.is_empty() {
        return None;
    }
    let after = &exec_path[app_end..];
    let is_main = after
        .strip_prefix("/Contents/MacOS/")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'));
    Some((bundle_path.to_string(), stem.to_string(), is_main))
}

fn trim_semver_tail(s: &str) -> &str {
    for (idx, _) in s.match_indices('-') {
        if s.as_bytes()
            .get(idx + 1)
            .is_some_and(|b| b.is_ascii_digit())
            && idx > 0
        {
            return &s[..idx];
        }
    }
    s
}

/// Extracts a standard bracketed multi-window IPC slot number (`[<slot>-<seq>]`
/// or `[<slot>:<id>]`) from the end of `argv[0]`, if present.
pub fn extract_ipc_slot(args: &[String]) -> Option<u32> {
    let a0 = args.first()?.trim_end();
    let inner = a0.strip_suffix(']')?.rsplit_once('[')?.1;
    let digits = inner.split_once(['-', ':'])?.0;
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse::<u32>().ok()
    } else {
        None
    }
}

fn is_generic_ipc_role(ctx: &str) -> bool {
    matches!(
        ctx,
        "" | "GPU"
            | "Network"
            | "Audio"
            | "Camera/Video"
            | "Storage"
            | "Node Worker"
            | "Extension"
            | "Renderer"
            | "Crashpad"
            | "ext-host"
            | "fileWatcher"
            | "shared-process"
            | "mcp-process"
            | "terminal pty-host"
            | "utility"
    )
}

/// Upgrades a kernel-truncated 31-byte `pbi_name` using `exec_path`, detects
/// inline `process.title` daemon tags (`<daemon>[<ver>]: <role>`), and
/// identifies `cursor-agent` workers running on a bundled `node` runtime.
pub fn refine_process_name(raw_name: &str, exec_path: &str, args: &[String]) -> String {
    if raw_name == "node"
        && args
            .first()
            .is_some_and(|a0| a0 == "cursor-agent" || a0.ends_with("/cursor-agent"))
    {
        return "cursor-agent".to_string();
    }
    if let Some(a0) = args.first() {
        if let Some((lhs, _)) = a0.split_once(": ") {
            let base = lhs.split('[').next().unwrap_or(lhs).trim();
            if !base.is_empty()
                && !base.contains('/')
                && !base.contains(' ')
                && base
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                && base.as_bytes()[0].is_ascii_alphabetic()
            {
                return base.to_string();
            }
        }
    }
    if raw_name.len() >= 31 {
        if let Some(base) = exec_path.rsplit('/').next().filter(|b| !b.is_empty()) {
            if base.starts_with(raw_name) && base.len() > raw_name.len() {
                return base.to_string();
            }
        }
    }
    raw_name.to_string()
}

fn read_pidpath(pid: i32) -> String {
    let mut buf = [0u8; 2048];
    // SAFETY: `buf` is writable for the length passed; `proc_pidpath` writes
    // at most that many bytes and returns how many (0 or less on error).
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    let Ok(n) = usize::try_from(len) else {
        return String::new();
    };
    if n == 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..n.min(buf.len())]).into_owned()
}

/// The most arguments of a process that are looked at.
const MAX_PROCARGS: usize = 28;
/// The first read of `KERN_PROCARGS2` uses a buffer of this size: enough for
/// most processes in one system call.
const PROCARGS_STACK_BYTES: usize = 4096;
/// The largest argument area that is read at all. (`kern.argmax` is 1 MiB;
/// what is wanted sits at its start.)
const PROCARGS_MAX_BYTES: usize = 256 * 1024;

/// One `sysctl(KERN_PROCARGS2)` of `pid` into `buf` (null: only ask for the
/// size). Returns the size the kernel reports, `None` if it refuses.
fn sysctl_procargs(pid: i32, buf: Option<&mut [u8]>) -> Option<usize> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let (ptr, mut size) = match buf {
        Some(buf) => (buf.as_mut_ptr().cast(), buf.len()),
        None => (std::ptr::null_mut(), 0),
    };
    // SAFETY: `mib` holds the 3 names passed. `ptr` is null, which asks only
    // for the size, or points to `size` writable bytes; the kernel writes at
    // most that many and stores the count in `size`.
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, ptr, &mut size, std::ptr::null_mut(), 0) };
    (rc == 0).then_some(size)
}

/// Reads the argument area of `pid` (`KERN_PROCARGS2`) and returns the bytes
/// the kernel wrote, borrowed from `stack` or `heap`.
///
/// An area that does not fit the buffer is not cut off at the buffer's end:
/// the kernel reports success, a size equal to the buffer's, the right `argc`
/// and zeros for everything after it, which would read as a process without
/// arguments. Measured on macOS 27 with a 4096-byte buffer: so for all 21 of
/// the 984 readable processes whose area is larger. A first read that fills
/// the buffer is therefore repeated with a buffer of the size the kernel
/// asks for.
fn read_procargs_bytes<'a>(
    pid: i32,
    stack: &'a mut [u8; PROCARGS_STACK_BYTES],
    heap: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    match sysctl_procargs(pid, Some(stack)) {
        Some(size) if size < stack.len() => return Some(&stack[..size]),
        // Filled to the brim, or refused for its size: ask how much it is.
        _ => {}
    }
    let needed = sysctl_procargs(pid, None)?;
    if needed == 0 || needed > PROCARGS_MAX_BYTES {
        return None;
    }
    // Some room to spare: the area can grow between the two calls.
    heap.clear();
    heap.resize(needed + 512, 0);
    let size = sysctl_procargs(pid, Some(heap))?;
    (size < heap.len()).then(|| &heap[..size])
}

/// Splits a `KERN_PROCARGS2` area into the arguments and the executable path.
///
/// The area is `argc`, the path, padding, then the `argc` argument strings,
/// then the environment. Every string counts towards `argc`, the empty ones
/// too: a process that has replaced its command line by a title leaves its
/// other arguments as empty strings, and counting only the non-empty ones
/// would read on past the arguments into the environment and hand
/// environment variables to whoever asked for the command line.
fn parse_procargs(area: &[u8]) -> (Vec<String>, String) {
    let Some(argc) = area.first_chunk::<4>().map(|b| i32::from_ne_bytes(*b)) else {
        return (Vec::new(), String::new());
    };
    let rest = &area[4..];
    let path_len = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let exec_path = String::from_utf8_lossy(&rest[..path_len]).into_owned();
    let Ok(argc) = usize::try_from(argc) else {
        return (Vec::new(), exec_path);
    };
    let after_path = &rest[path_len..];
    let padding = after_path
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(after_path.len());
    let args = after_path[padding..]
        .split(|&b| b == 0)
        .take(argc.min(MAX_PROCARGS))
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (args, exec_path)
}

fn read_procargs_and_exec(pid: i32, heap: &mut Vec<u8>) -> (Vec<String>, String) {
    let mut stack = [0u8; PROCARGS_STACK_BYTES];
    let (args, mut exec_path) = match read_procargs_bytes(pid, &mut stack, heap) {
        Some(area) => parse_procargs(area),
        None => (Vec::new(), String::new()),
    };
    if exec_path.is_empty() {
        exec_path = read_pidpath(pid);
    }
    if exec_path.is_empty() {
        if let Some(a0) = args.first().filter(|s| s.starts_with('/')) {
            exec_path = a0.clone();
        }
    }
    (args, exec_path)
}

/// Synthetic negative PID representing unreadable root/kernel processes (`EPERM`
/// when running without `sudo`), so `All Processes` accounts for 100% of measured
/// hardware CPU and DRAM rails.
pub const KERNEL_SYNTH_PID: i32 = -1;

fn mach_ticks_to_ns(ticks: u64) -> u64 {
    #[repr(C)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }
    extern "C" {
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> c_int;
    }
    static TB: OnceLock<(u64, u64)> = OnceLock::new();
    let &(numer, denom) = TB.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
        // SAFETY: `info` is a valid, aligned `mach_timebase_info_data_t`
        // (two `u32`) for the call to fill.
        if unsafe { mach_timebase_info(&raw mut info) } == 0 && info.denom > 0 {
            (info.numer as u64, info.denom as u64)
        } else {
            (1, 1)
        }
    });
    ((ticks as u128) * (numer as u128) / (denom as u128)) as u64
}

fn parse_creator_pid_and_name(creator: &str) -> Option<(i32, String)> {
    let rest = creator.strip_prefix("pid ")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let pid = digits.parse::<i32>().ok().filter(|&p| p > 0)?;
    let name = rest[digits.len()..]
        .trim_start_matches([',', ' '])
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    Some((pid, name.trim().to_string()))
}

/// Reads monotonic GPU execution nanoseconds and client name per PID from the
/// user clients of the GPU accelerator in IORegistry (unprivileged C FFI,
/// covers ALL UIDs including `WindowServer` and system XPC services).
///
/// The clients (`AGXDeviceUserClient` on Apple Silicon) are children of the
/// accelerator in the IOService plane. They cannot be found by matching their
/// class: a user client is never registered for matching (`ioreg` shows them
/// as `!registered, !matched`), so `IOServiceGetMatchingServices` returns no
/// object for it (measured on macOS 27.0.1: 0 matches against 148 entries in
/// the registry). The accelerator itself is registered, and every chip's
/// driver is a subclass of `IOAccelerator`.
///
/// A child counts as a GPU client by what it publishes
/// (`IOUserClientCreator` and `AppUsage[].accumulatedGPUTime`), not by its
/// class name, so a renamed client class on a future chip is still read.
pub fn read_gpu_clients() -> HashMap<i32, (String, u64)> {
    use crate::iokit_ffi::{
        IOIteratorNext, IOObjectRelease, IORegistryEntryGetChildIterator,
        IOServiceGetMatchingServices, IOServiceMatching,
    };

    let mut out: HashMap<i32, (String, u64)> = HashMap::new();
    // SAFETY: both names are NUL-terminated. `IOServiceGetMatchingServices`
    // consumes the matching dictionary. Every object the two iterators hand
    // out, and both iterators, are released exactly once below; the handles
    // are used only between their creation and that release.
    unsafe {
        let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
        if matching.is_null() {
            return out;
        }
        let mut accelerators: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut accelerators) != 0 || accelerators == 0 {
            return out;
        }
        loop {
            let accelerator = IOIteratorNext(accelerators);
            if accelerator == 0 {
                break;
            }
            let mut clients: u32 = 0;
            if IORegistryEntryGetChildIterator(accelerator, c"IOService".as_ptr(), &mut clients)
                == 0
                && clients != 0
            {
                loop {
                    let client = IOIteratorNext(clients);
                    if client == 0 {
                        break;
                    }
                    add_gpu_client(client, &mut out);
                    IOObjectRelease(client);
                }
                IOObjectRelease(clients);
            }
            IOObjectRelease(accelerator);
        }
        IOObjectRelease(accelerators);
    }
    out
}

/// Adds the GPU time of one accelerator client to its creator's total in
/// `out`. Entries that publish no creator or no GPU time add nothing.
///
/// The whole property dictionary is copied in one call: a client publishes
/// two to four properties, and one copy is cheaper than one call per property
/// (measured over 148 clients: 1.4 ms against 2.0 ms).
///
/// # Safety
/// `entry` must be a live IORegistry entry handle.
unsafe fn add_gpu_client(entry: u32, out: &mut HashMap<i32, (String, u64)>) {
    let mut props: core_foundation_sys::dictionary::CFMutableDictionaryRef = std::ptr::null_mut();
    if crate::iokit_ffi::IORegistryEntryCreateCFProperties(
        entry,
        &mut props,
        core_foundation_sys::base::kCFAllocatorDefault,
        0,
    ) != 0
        || props.is_null()
    {
        return;
    }
    let dict = props as core_foundation_sys::dictionary::CFDictionaryRef;
    let creator = crate::cf_utils::cfdict_get_string(dict, "IOUserClientCreator")
        .as_deref()
        .and_then(parse_creator_pid_and_name);
    if let Some((pid, cname)) = creator {
        // The cf_utils getters check the type of every value they are handed,
        // so a missing or differently typed `AppUsage` reads as no entries.
        let usage =
            crate::cf_utils::cfdict_get(dict, "AppUsage") as core_foundation_sys::array::CFArrayRef;
        let mut sum_ns = 0u64;
        for i in 0..crate::cf_utils::cfarray_len(usage) {
            let item = crate::cf_utils::cfarray_get(usage, i)
                as core_foundation_sys::dictionary::CFDictionaryRef;
            if let Some(ns) = crate::cf_utils::cfdict_get_i64(item, "accumulatedGPUTime") {
                if ns > 0 {
                    sum_ns = sum_ns.saturating_add(ns as u64);
                }
            }
        }
        if sum_ns > 0 {
            let slot = out.entry(pid).or_insert_with(|| (cname.clone(), 0));
            if slot.0.is_empty() && !cname.is_empty() {
                slot.0 = cname;
            }
            slot.1 = slot.1.saturating_add(sum_ns);
        }
    }
    core_foundation_sys::base::CFRelease(props as _);
}

/// Silent on-screen window metadata per owner PID from CoreGraphics.
/// Never triggers TCC permission prompts; includes `window_title` automatically
/// when the host terminal already has Screen Recording access.
#[derive(Debug, Clone, Default)]
pub struct WindowContext {
    pub owner_name: String,
    pub primary_title: String,
    pub window_count: u16,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowListCopyWindowInfo(
        option: u32,
        relative_to_window: u32,
    ) -> core_foundation_sys::array::CFArrayRef;
}

#[link(name = "AppKit", kind = "framework")]
#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const libc::c_char) -> *mut libc::c_void;
    fn sel_registerName(name: *const libc::c_char) -> *mut libc::c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut libc::c_void;
    fn objc_autoreleasePoolPop(pool: *mut libc::c_void);
}

/// The text of an `NSString`, without control characters; empty for nil.
///
/// # Safety
/// `ns` must be nil or a live `NSString`. (`UTF8String` returns a pointer
/// that lives as long as the string or the current autorelease pool; it is
/// copied here before either can go.)
unsafe fn nsstring_to_rust(ns: *mut libc::c_void) -> String {
    if ns.is_null() {
        return String::new();
    }
    type MsgCStr =
        unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void) -> *const libc::c_char;
    let send_cstr: MsgCStr = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let utf8_ptr = send_cstr(ns, sel_registerName(c"UTF8String".as_ptr()));
    if utf8_ptr.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(utf8_ptr)
        .to_string_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Raises and focuses all windows of the application owning `pid` (`[w]` in TUI).
pub fn focus_process_window(pid: i32) -> Result<String, &'static str> {
    if pid <= 1 {
        return Err("Selected row has no application window");
    }
    // SAFETY: every message goes through `objc_msgSend` cast to the exact
    // signature of the method it names (arguments and return type), as the
    // Objective-C runtime requires. The receivers are the class, or objects
    // just returned and checked for nil where a nil would matter (a message
    // to nil returns nil). Everything returned is autoreleased into the pool
    // pushed here, which is popped on every path, after the last use: the
    // strings are copied to Rust before that.
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let cls = objc_getClass(c"NSRunningApplication".as_ptr());
        if cls.is_null() {
            objc_autoreleasePoolPop(pool);
            return Err("AppKit unavailable");
        }
        type MsgPid =
            unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, i32) -> *mut libc::c_void;
        type MsgVoid = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void);
        type MsgObj =
            unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void) -> *mut libc::c_void;
        type MsgAct = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, usize) -> bool;

        let get_app: MsgPid = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_void: MsgVoid = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_obj: MsgObj = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_act: MsgAct = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());

        let app = get_app(
            cls,
            sel_registerName(c"runningApplicationWithProcessIdentifier:".as_ptr()),
            pid,
        );
        if app.is_null() {
            objc_autoreleasePoolPop(pool);
            return Err("Process has no GUI application session");
        }
        let mut app_name =
            nsstring_to_rust(send_obj(app, sel_registerName(c"localizedName".as_ptr())));
        let bundle_url = send_obj(app, sel_registerName(c"bundleURL".as_ptr()));
        let mut bundle_path = if !bundle_url.is_null() {
            nsstring_to_rust(send_obj(bundle_url, sel_registerName(c"path".as_ptr())))
        } else {
            String::new()
        };
        if bundle_path.is_empty() {
            if let Some((bp, bstem, _)) = extract_outer_app_bundle(&read_pidpath(pid)) {
                bundle_path = bp;
                if app_name.is_empty() {
                    app_name = bstem;
                }
            }
        }
        if app_name.is_empty() {
            app_name = process_name(pid);
        }

        send_void(app, sel_registerName(c"unhide".as_ptr()));
        // 3 = NSApplicationActivateAllWindows (1) | NSApplicationActivateIgnoringOtherApps (2)
        let _ = send_act(app, sel_registerName(c"activateWithOptions:".as_ptr()), 3);
        objc_autoreleasePoolPop(pool);

        // Always invoke LaunchServices `/usr/bin/open -a <bundle.app>` when available:
        // on macOS 14+ WindowServer ignores direct `activateWithOptions:` from child
        // CLI processes inside a terminal, AND `open -a` dispatches `kAEReopenApplication`
        // (`"rapp"`), switching Spaces, unminimizing, or reopening a `⌘W`-closed window!
        if bundle_path.ends_with(".app") {
            // Run from a thread of its own, which waits for `open` to exit:
            // the key press returns at once, and the child is reaped. (A
            // child that is spawned and never waited for stays in the
            // process table as a zombie until macpow exits, one per press.)
            // The wait is bounded; `open` is killed if it outlasts it.
            let _ = std::thread::Builder::new()
                .name("open-app".into())
                .spawn(move || {
                    let _ = crate::process_utils::command_output_timeout(
                        "/usr/bin/open",
                        &["-a", &bundle_path],
                        Duration::from_secs(10),
                    );
                });
        }
        Ok(app_name)
    }
}

type CgsMainConnFn = unsafe extern "C" fn() -> i32;
type CgsCopySpacesFn = unsafe extern "C" fn(
    i32,
    i32,
    core_foundation_sys::array::CFArrayRef,
) -> core_foundation_sys::array::CFArrayRef;

fn skylight_space_fns() -> Option<(CgsMainConnFn, CgsCopySpacesFn)> {
    static FNS: std::sync::OnceLock<Option<(CgsMainConnFn, CgsCopySpacesFn)>> =
        std::sync::OnceLock::new();
    // SAFETY: the path and the symbol names are NUL-terminated. The library
    // is never closed, so the symbols stay valid for the life of the
    // process. Each is cast to the C signature the function has in SkyLight
    // (`int CGSMainConnectionID(void)`,
    // `CFArrayRef CGSCopySpacesForWindows(int, int, CFArrayRef)`); these are
    // private, so the signatures rest on how they are used elsewhere, not on
    // a header.
    *FNS.get_or_init(|| unsafe {
        let handle = libc::dlopen(
            c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(),
            libc::RTLD_LAZY,
        );
        if handle.is_null() {
            return None;
        }
        let main_sym = libc::dlsym(handle, c"CGSMainConnectionID".as_ptr());
        let copy_sym = libc::dlsym(handle, c"CGSCopySpacesForWindows".as_ptr());
        if main_sym.is_null() || copy_sym.is_null() {
            return None;
        }
        Some((
            std::mem::transmute::<*mut libc::c_void, CgsMainConnFn>(main_sym),
            std::mem::transmute::<*mut libc::c_void, CgsCopySpacesFn>(copy_sym),
        ))
    })
}

pub fn read_window_context_by_pid() -> HashMap<i32, WindowContext> {
    const OPTION_EXCLUDE_DESKTOP: u32 = 1 << 4;
    let mut out: HashMap<i32, WindowContext> = HashMap::new();
    let sl_fns = skylight_space_fns();
    // SAFETY: `main_fn` is `CGSMainConnectionID`, which takes no arguments.
    let cgs_cid = sl_fns.map(|(main_fn, _)| unsafe { main_fn() }).unwrap_or(0);
    // SAFETY: `CGWindowListCopyWindowInfo` returns an array this function
    // owns and releases once, after the loop; the window dictionaries and
    // their values are borrowed from it and read (through the type-checking
    // `cf_utils` getters) only inside the loop. The one-element array built
    // for `CGSCopySpacesForWindows` retains its element and is released
    // right after the call, as is the array that call returns (Copy rule).
    unsafe {
        // Query all non-desktop windows across all Spaces, then require either
        // `kCGWindowIsOnscreen == true` OR membership in at least one active macOS Space
        // (`CGSCopySpacesForWindows`). This keeps windows on other Desktops / Fullscreen
        // Spaces visible while immediately dropping `⌘W`-closed (`orderOut:`) windows!
        let arr = CGWindowListCopyWindowInfo(OPTION_EXCLUDE_DESKTOP, 0);
        if !arr.is_null() {
            let n = crate::cf_utils::cfarray_len(arr);
            for i in 0..n {
                let dict = crate::cf_utils::cfarray_get(arr, i)
                    as core_foundation_sys::dictionary::CFDictionaryRef;
                let layer = crate::cf_utils::cfdict_get_i64(dict, "kCGWindowLayer").unwrap_or(0);
                if layer != 0 {
                    continue;
                }
                let alpha = crate::cf_utils::cfdict_get_f64(dict, "kCGWindowAlpha").unwrap_or(1.0);
                if alpha <= 0.01 {
                    continue;
                }
                if let Some(bounds) = crate::cf_utils::cfdict_get_dict(dict, "kCGWindowBounds") {
                    let w = crate::cf_utils::cfdict_get_f64(bounds, "Width").unwrap_or(0.0);
                    let h = crate::cf_utils::cfdict_get_f64(bounds, "Height").unwrap_or(0.0);
                    if w < 60.0 || h < 60.0 {
                        continue;
                    }
                }
                let Some(pid64) = crate::cf_utils::cfdict_get_i64(dict, "kCGWindowOwnerPID") else {
                    continue;
                };
                let Ok(pid) = i32::try_from(pid64) else {
                    continue;
                };
                if pid <= 0 {
                    continue;
                }
                let is_onscreen =
                    crate::cf_utils::cfdict_get_bool(dict, "kCGWindowIsOnscreen").unwrap_or(false);
                if !is_onscreen {
                    // Skip expensive synchronous SkyLight Mach RPC if this PID already
                    // has a confirmed visible/Space window!
                    if out.get(&pid).is_some_and(|e| e.window_count > 0) {
                        continue;
                    }
                    let Some((_, copy_spaces)) = sl_fns else {
                        continue;
                    };
                    if cgs_cid == 0 {
                        continue;
                    }
                    let wnum_ref = crate::cf_utils::cfdict_get(dict, "kCGWindowNumber");
                    if wnum_ref.is_null() {
                        continue;
                    }
                    let mut elem = wnum_ref;
                    let warr = core_foundation_sys::array::CFArrayCreate(
                        core_foundation_sys::base::kCFAllocatorDefault,
                        &raw mut elem,
                        1,
                        &core_foundation_sys::array::kCFTypeArrayCallBacks,
                    );
                    if warr.is_null() {
                        continue;
                    }
                    let spaces = copy_spaces(cgs_cid, 0x7, warr);
                    core_foundation_sys::base::CFRelease(warr as _);
                    if spaces.is_null() {
                        continue;
                    }
                    let space_cnt = crate::cf_utils::cfarray_len(spaces);
                    core_foundation_sys::base::CFRelease(spaces as _);
                    if space_cnt <= 0 {
                        continue;
                    }
                }
                let entry = out.entry(pid).or_default();
                entry.window_count = entry.window_count.saturating_add(1);
                if entry.owner_name.is_empty() {
                    if let Some(owner) =
                        crate::cf_utils::cfdict_get_string(dict, "kCGWindowOwnerName")
                    {
                        entry.owner_name = owner.chars().filter(|c| !c.is_control()).collect();
                    }
                }
                if entry.primary_title.is_empty() {
                    if let Some(title) = crate::cf_utils::cfdict_get_string(dict, "kCGWindowName") {
                        let clean: String = title.chars().filter(|c| !c.is_control()).collect();
                        let trimmed = clean.trim();
                        if !trimmed.is_empty() {
                            entry.primary_title = if trimmed.chars().count() <= 44 {
                                trimmed.to_string()
                            } else {
                                let head: String = trimmed.chars().take(43).collect();
                                format!("{head}…")
                            };
                        }
                    }
                }
            }
            core_foundation_sys::base::CFRelease(arr as _);
        }
    }
    out
}

/// One process's counters from a single scan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessSample {
    pub name: String,
    pub ppid: i32,
    pub rpid: i32,
    pub ipc_slot: Option<u32>,
    pub context: String,
    pub system_pool: bool,
    pub outer_bundle: Option<(String, String, bool)>,
    pub argv_domains: Vec<String>,
    /// Energy used since the process started, in nanojoules.
    pub energy_nj: u64,
    /// Performance / Super-tier CPU energy in nanojoules (`ri_penergy_nj`).
    pub penergy_nj: u64,
    /// Monotonic CPU active nanoseconds of the process itself
    /// (`ri_user_time + ri_system_time`; reaped children are not included).
    pub cpu_time_ns: u64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    pub phys_mem_bytes: u64,
    pub peak_mem_bytes: u64,
    pub pageins: u64,
    /// Per-core timer/interrupt wakeups (`ri_interrupt_wkups`, Activity Monitor's "Idle Wake Ups").
    pub interrupt_wkups: u64,
    /// Full-SoC deep package idle exits (`ri_pkg_idle_wkups`).
    pub pkg_idle_wkups: u64,
    /// Kernel start timestamp (`ri_proc_start_abstime`), 0 when synthetic.
    pub start_abstime: u64,
}

impl ProcessSample {
    /// This process as it was when it started: the same process with every
    /// cumulative counter at zero. What a process born since the last scan
    /// is tracked from, so that all it has used so far counts.
    fn at_birth(&self) -> Self {
        Self {
            energy_nj: 0,
            penergy_nj: 0,
            cpu_time_ns: 0,
            disk_read_bytes: 0,
            disk_write_bytes: 0,
            pageins: 0,
            interrupt_wkups: 0,
            pkg_idle_wkups: 0,
            ..self.clone()
        }
    }
}

/// Counters of every readable process, by pid.
pub type ProcessScan = HashMap<i32, ProcessSample>;

/// Room for this many pids to begin with; the list grows when it fills up.
const INITIAL_PIDS: usize = 4096;
/// Never ask for more than this many: a count beyond it is not a process
/// table (`kern.maxproc` is in the thousands), and the buffer size is passed
/// to the kernel as a C `int` of bytes.
const MAX_PIDS: usize = 1 << 20;

/// Fills `pids` with the pid of every process and returns how many there are.
///
/// `proc_listallpids` stores what fits and reports how many it stored, so a
/// list that comes back full may have been cut short: the processes beyond
/// it would be missing from the scan, and with them their power. The buffer
/// is then doubled and the list read again.
fn list_all_pids(pids: &mut Vec<i32>) -> usize {
    if pids.len() < INITIAL_PIDS {
        pids.resize(INITIAL_PIDS, 0);
    }
    fill_pid_list(pids)
}

/// [`list_all_pids`] starting from the buffer as it is (at least one entry).
fn fill_pid_list(pids: &mut Vec<i32>) -> usize {
    if pids.is_empty() {
        pids.push(0);
    }
    loop {
        // SAFETY: `pids` is a writable buffer of `size_of_val` bytes, the
        // size passed; the kernel writes at most that many.
        let stored = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                std::mem::size_of_val(pids.as_slice()) as c_int,
            )
        };
        let stored = usize::try_from(stored).unwrap_or(0).min(pids.len());
        if stored < pids.len() || pids.len() >= MAX_PIDS {
            return stored;
        }
        let doubled = (pids.len() * 2).min(MAX_PIDS);
        pids.resize(doubled, 0);
    }
}

/// Stateful scanner that caches `(start_abstime, ri_uuid) -> (ppid, name, context)`
/// across ticks so `proc_pidinfo` and `KERN_PROCARGS2` are only called when a
/// new process appears or executes a new binary.
struct CachedIdentity {
    start_abstime: u64,
    uuid: [u8; 16],
    ppid: i32,
    rpid: i32,
    ipc_slot: Option<u32>,
    name: String,
    context: String,
    system_pool: bool,
    outer_bundle: Option<(String, String, bool)>,
    argv_domains: Vec<String>,
}

#[derive(Default)]
pub struct ProcessScanner {
    name_cache: HashMap<i32, CachedIdentity>,
    /// The pid list of the last scan; kept to keep its size.
    pids: Vec<i32>,
    /// Buffer for argument areas too large for the stack; kept between
    /// processes and scans so that the rare large one allocates nothing.
    procargs_heap: Vec<u8>,
    /// `mach_absolute_time` when the last scan began; 0 before the first.
    scan_began_abstime: u64,
}

impl ProcessScanner {
    /// When the last [`scan`](Self::scan) began, on the clock of
    /// `ProcessSample::start_abstime` (`mach_absolute_time`). Pass it to the
    /// tracker as `ProcessHwContext::scan_abstime`.
    pub fn scan_began_abstime(&self) -> u64 {
        self.scan_began_abstime
    }

    /// Scans all processes, returning `(readable_scan, unreadable_eperm_count)`.
    pub fn scan(&mut self) -> (ProcessScan, u32) {
        extern "C" {
            fn mach_absolute_time() -> u64;
        }
        // SAFETY: takes no arguments and reads a clock.
        self.scan_began_abstime = unsafe { mach_absolute_time() };
        let flavor = rusage_flavor();
        let mut pids = std::mem::take(&mut self.pids);
        let stored = list_all_pids(&mut pids);

        let mut scan = ProcessScan::with_capacity(stored);
        let mut unreadable = 0u32;
        for &pid in &pids[..stored] {
            if pid <= 0 {
                continue;
            }
            let Some(info) = read_rusage(pid, flavor) else {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
                    unreadable += 1;
                }
                continue;
            };
            let identity_valid = info.ri_proc_start_abstime != 0 || info.ri_uuid != [0; 16];
            let (ppid, rpid, ipc_slot, name, context, system_pool, outer_bundle, argv_domains) =
                match self.name_cache.get(&pid) {
                    Some(cached)
                        if identity_valid
                            && cached.start_abstime == info.ri_proc_start_abstime
                            && cached.uuid == info.ri_uuid =>
                    {
                        (
                            cached.ppid,
                            cached.rpid,
                            cached.ipc_slot,
                            cached.name.clone(),
                            cached.context.clone(),
                            cached.system_pool,
                            cached.outer_bundle.clone(),
                            cached.argv_domains.clone(),
                        )
                    }
                    _ => {
                        let (fresh_ppid, fresh_rpid, raw_name) = read_ppid_rpid_and_name(pid);
                        let (args, exec_path) =
                            read_procargs_and_exec(pid, &mut self.procargs_heap);
                        let fresh_name = refine_process_name(&raw_name, &exec_path, &args);
                        let slot = extract_ipc_slot(&args);
                        let is_sys = is_system_pool_path(&exec_path);
                        let bundle = extract_outer_app_bundle(&exec_path);
                        let domains = extract_host_hints_from_args(&fresh_name, &args);
                        let mut fresh_ctx = parse_procargs_context(&fresh_name, &args);
                        if fresh_ctx.is_empty() {
                            if let Some((_, ref bstem, is_main)) = bundle {
                                if !is_main
                                    && !fresh_name.to_lowercase().contains(&bstem.to_lowercase())
                                {
                                    fresh_ctx = bstem.clone();
                                }
                            }
                        }
                        if identity_valid {
                            self.name_cache.insert(
                                pid,
                                CachedIdentity {
                                    start_abstime: info.ri_proc_start_abstime,
                                    uuid: info.ri_uuid,
                                    ppid: fresh_ppid,
                                    rpid: fresh_rpid,
                                    ipc_slot: slot,
                                    name: fresh_name.clone(),
                                    context: fresh_ctx.clone(),
                                    system_pool: is_sys,
                                    outer_bundle: bundle.clone(),
                                    argv_domains: domains.clone(),
                                },
                            );
                        }
                        (
                            fresh_ppid, fresh_rpid, slot, fresh_name, fresh_ctx, is_sys, bundle,
                            domains,
                        )
                    }
                };
            scan.insert(
                pid,
                ProcessSample {
                    name,
                    ppid,
                    rpid,
                    ipc_slot,
                    context,
                    system_pool,
                    outer_bundle,
                    argv_domains,
                    energy_nj: info.energy_nj(flavor),
                    penergy_nj: info.penergy_nj(flavor),
                    cpu_time_ns: mach_ticks_to_ns(info.own_cpu_ticks()),
                    disk_read_bytes: info.ri_diskio_bytesread,
                    disk_write_bytes: info.ri_diskio_byteswritten,
                    phys_mem_bytes: info.ri_phys_footprint,
                    peak_mem_bytes: info.ri_lifetime_max_phys_footprint,
                    pageins: info.ri_pageins,
                    interrupt_wkups: info.ri_interrupt_wkups,
                    pkg_idle_wkups: info.ri_pkg_idle_wkups,
                    start_abstime: info.ri_proc_start_abstime,
                },
            );
        }
        self.name_cache.retain(|pid, _| scan.contains_key(pid));
        self.pids = pids;
        (scan, unreadable)
    }
}

/// Scans all processes. Without root only the current user's processes are
/// readable; the rest are left out.
pub fn read_all_process_energy() -> ProcessScan {
    ProcessScanner::default().scan().0
}

// ── Accounting ───────────────────────────────────────────────────────────────

/// Power is averaged over this much history.
const POWER_WINDOW: Duration = Duration::from_secs(5);
/// An exited process stays listed (as `alive: false`) for this long, so that
/// the energy it used does not vanish from view the moment it exits.
const KEEP_DEAD_FOR: Duration = Duration::from_secs(30);
/// Processes reported per update, picked by session energy.
const MAX_REPORTED: usize = 50;
/// Two readings closer together than this say nothing useful about power.
const MIN_SPAN_SECS: f64 = 0.01;

/// Readings of a cumulative energy counter covering the last [`POWER_WINDOW`].
///
/// Remains in inline `Steady` state (**0 heap bytes**) whenever the counter is
/// unchanging (such as `gpu_window`, `ssd_window`, `p_window`, and sleeping
/// processes across 1,500+ PIDs), allocating a small ring buffer only while the
/// counter is actively advancing and freeing it back to `Steady` once idle.
#[derive(Default)]
enum EnergyWindow {
    #[default]
    Empty,
    Steady {
        front_at: Instant,
        prev_at: Instant,
        val: u64,
    },
    Active(VecDeque<(Instant, u64)>),
}

impl EnergyWindow {
    fn push(&mut self, now: Instant, energy_nj: u64) {
        match self {
            Self::Empty => {
                *self = Self::Steady {
                    front_at: now,
                    prev_at: now,
                    val: energy_nj,
                };
            }
            Self::Steady {
                front_at,
                prev_at,
                val,
            } => {
                let eff_front = if now.duration_since(*prev_at) >= POWER_WINDOW {
                    *prev_at
                } else if now.duration_since(*front_at) > POWER_WINDOW {
                    now - POWER_WINDOW
                } else {
                    *front_at
                };
                if energy_nj == *val {
                    *front_at = eff_front;
                    *prev_at = now;
                } else {
                    let mut dq = VecDeque::with_capacity(24);
                    dq.push_back((eff_front, *val));
                    if *prev_at > eff_front && now.duration_since(*prev_at) < POWER_WINDOW {
                        dq.push_back((*prev_at, *val));
                    }
                    dq.push_back((now, energy_nj));
                    while dq
                        .get(1)
                        .is_some_and(|&(t, _)| now.duration_since(t) >= POWER_WINDOW)
                    {
                        dq.pop_front();
                    }
                    *self = Self::Active(dq);
                }
            }
            Self::Active(dq) => {
                dq.push_back((now, energy_nj));
                while dq
                    .get(1)
                    .is_some_and(|&(t, _)| now.duration_since(t) >= POWER_WINDOW)
                {
                    dq.pop_front();
                }
                if dq.front().is_some_and(|&(_, v)| v == energy_nj)
                    && dq.iter().all(|&(_, v)| v == energy_nj)
                {
                    let f_at = dq.front().map_or(now, |&(t, _)| t);
                    *self = Self::Steady {
                        front_at: f_at,
                        prev_at: now,
                        val: energy_nj,
                    };
                }
            }
        }
    }

    fn rate_per_sec(&self) -> f64 {
        let Self::Active(dq) = self else {
            return 0.0;
        };
        let (Some(&(t0, e0)), Some(&(t1, e1))) = (dq.front(), dq.back()) else {
            return 0.0;
        };
        let secs = t1.duration_since(t0).as_secs_f64();
        if secs < MIN_SPAN_SECS {
            return 0.0;
        }
        e1.saturating_sub(e0) as f64 / secs
    }

    fn power_w(&self) -> f32 {
        (self.rate_per_sec() / 1e9) as f32
    }
}

/// Signed rate of change of a gauge (e.g. `phys_mem_bytes`) over a 3s window.
/// Stays in zero-heap `Steady` state while a process's footprint is constant.
#[derive(Default)]
enum SignedGaugeWindow {
    #[default]
    Empty,
    Steady {
        front_at: Instant,
        prev_at: Instant,
        val: u64,
    },
    Active(VecDeque<(Instant, u64)>),
}

const MEM_RATE_WINDOW: Duration = Duration::from_secs(3);

impl SignedGaugeWindow {
    fn push(&mut self, now: Instant, val: u64) {
        match self {
            Self::Empty => {
                *self = Self::Steady {
                    front_at: now,
                    prev_at: now,
                    val,
                };
            }
            Self::Steady {
                front_at,
                prev_at,
                val: prev_val,
            } => {
                let eff_front = if now.duration_since(*prev_at) >= MEM_RATE_WINDOW {
                    *prev_at
                } else if now.duration_since(*front_at) > MEM_RATE_WINDOW {
                    now - MEM_RATE_WINDOW
                } else {
                    *front_at
                };
                if val == *prev_val {
                    *front_at = eff_front;
                    *prev_at = now;
                } else {
                    let mut dq = VecDeque::with_capacity(16);
                    dq.push_back((eff_front, *prev_val));
                    if *prev_at > eff_front && now.duration_since(*prev_at) < MEM_RATE_WINDOW {
                        dq.push_back((*prev_at, *prev_val));
                    }
                    dq.push_back((now, val));
                    while dq
                        .get(1)
                        .is_some_and(|&(t, _)| now.duration_since(t) >= MEM_RATE_WINDOW)
                    {
                        dq.pop_front();
                    }
                    *self = Self::Active(dq);
                }
            }
            Self::Active(dq) => {
                dq.push_back((now, val));
                while dq
                    .get(1)
                    .is_some_and(|&(t, _)| now.duration_since(t) >= MEM_RATE_WINDOW)
                {
                    dq.pop_front();
                }
                if dq.front().is_some_and(|&(_, v)| v == val) && dq.iter().all(|&(_, v)| v == val) {
                    let f_at = dq.front().map_or(now, |&(t, _)| t);
                    *self = Self::Steady {
                        front_at: f_at,
                        prev_at: now,
                        val,
                    };
                }
            }
        }
    }

    fn signed_rate_per_sec(&self) -> f64 {
        let Self::Active(dq) = self else {
            return 0.0;
        };
        let (Some(&(t0, v0)), Some(&(t1, v1))) = (dq.front(), dq.back()) else {
            return 0.0;
        };
        let secs = t1.duration_since(t0).as_secs_f64();
        if secs < MIN_SPAN_SECS {
            return 0.0;
        }
        (v1 as f64 - v0 as f64) / secs
    }
}

type SocketKey = (u8, u16, IpAddr, u16);
type EndpointIpKey = (IpAddr, u16, String);

const MAX_TRACKED_ENDPOINTS_PER_PID: usize = 256;
const KEEP_TRACKED_ENDPOINTS_PER_PID: usize = 128;
const MAX_REPORTED_ENDPOINTS_PER_SIDE: usize = 12;

struct TrackedEndpoint {
    session_rx: u64,
    session_tx: u64,
    rates: (f64, f64),
}

/// What the tracker remembers about one process.
struct Tracked {
    name: String,
    ppid: i32,
    rpid: i32,
    ipc_slot: Option<u32>,
    context: String,
    system_pool: bool,
    outer_bundle: Option<(String, String, bool)>,
    argv_domains: Vec<String>,
    start_abstime: u64,
    /// Last kernel counter value, to form the next delta.
    energy_nj: u64,
    penergy_nj: u64,
    cpu_time_ns: u64,
    /// CPU energy used since the tracker first saw the process.
    session_nj: u64,
    session_p_nj: u64,
    session_e_nj: u64,
    session_gpu_nj: u64,
    session_dram_nj: u64,
    session_ssd_nj: u64,
    window: EnergyWindow,
    /// The share of `window` spent on the performance cores. There is no
    /// window for the efficiency cores: their power is the difference.
    p_window: EnergyWindow,
    gpu_window: EnergyWindow,
    dram_window: EnergyWindow,
    ssd_window: EnergyWindow,
    gpu_time_ns: Option<u64>,
    interrupt_wkups: u64,
    pkg_idle_wkups: u64,
    session_wakeups: u64,
    session_pkg_wakeups: u64,
    wakeup_window: EnergyWindow,
    pkg_wakeup_window: EnergyWindow,
    last_seen: Instant,
    disk_read_bytes: u64,
    disk_write_bytes: u64,
    session_disk_read: u64,
    session_disk_write: u64,
    disk_prev: (u64, u64, Instant),
    disk_rates: (f64, f64),
    net_rx_bytes: u64,
    net_tx_bytes: u64,
    session_net_rx: u64,
    session_net_tx: u64,
    net_prev: Option<(u64, u64, Instant)>,
    net_rates: (f64, f64),
    net_sockets_seeded: bool,
    net_last_poll_at: Instant,
    net_last_active_at: Instant,
    net_sockets_prev: HashMap<SocketKey, (u64, u64)>,
    /// Short-lived remote sockets observed via 250 ms XNU `PROC_PIDFDSOCKETINFO`
    /// between 2-second `nettop` snapshots (`SocketKey -> EndpointIpKey`).
    transient_fast_skeys: HashMap<SocketKey, EndpointIpKey>,
    /// Tick observation count per endpoint key since the previous `nettop` poll.
    transient_fast_weights: HashMap<EndpointIpKey, u32>,
    net_endpoints: HashMap<EndpointIpKey, TrackedEndpoint>,
    evicted_endpoint_bytes: (u64, u64),
    evicted_endpoint_count: usize,
    phys_mem_bytes: u64,
    peak_mem_bytes: u64,
    pageins: u64,
    session_pageins: u64,
    session_cpu_ns: u64,
    mem_window: SignedGaugeWindow,
}

impl Tracked {
    /// Starts tracking at the current counter value: energy and I/O the process
    /// did before we first saw it are not part of this session.
    fn new(sample: &ProcessSample, now: Instant) -> Self {
        let mut window = EnergyWindow::default();
        window.push(now, 0);
        let mut p_window = EnergyWindow::default();
        p_window.push(now, 0);
        let mut gpu_window = EnergyWindow::default();
        gpu_window.push(now, 0);
        let mut dram_window = EnergyWindow::default();
        dram_window.push(now, 0);
        let mut ssd_window = EnergyWindow::default();
        ssd_window.push(now, 0);
        let mut wakeup_window = EnergyWindow::default();
        wakeup_window.push(now, 0);
        let mut pkg_wakeup_window = EnergyWindow::default();
        pkg_wakeup_window.push(now, 0);
        let mut mem_window = SignedGaugeWindow::default();
        mem_window.push(now, sample.phys_mem_bytes);
        Self {
            name: sample.name.clone(),
            ppid: sample.ppid,
            rpid: sample.rpid,
            ipc_slot: sample.ipc_slot,
            context: sample.context.clone(),
            system_pool: sample.system_pool,
            outer_bundle: sample.outer_bundle.clone(),
            argv_domains: sample.argv_domains.clone(),
            start_abstime: sample.start_abstime,
            energy_nj: sample.energy_nj,
            penergy_nj: sample.penergy_nj,
            cpu_time_ns: sample.cpu_time_ns,
            session_nj: 0,
            session_p_nj: 0,
            session_e_nj: 0,
            session_gpu_nj: 0,
            session_dram_nj: 0,
            session_ssd_nj: 0,
            window,
            p_window,
            gpu_window,
            dram_window,
            ssd_window,
            gpu_time_ns: None,
            interrupt_wkups: sample.interrupt_wkups.max(sample.pkg_idle_wkups),
            pkg_idle_wkups: sample.pkg_idle_wkups,
            session_wakeups: 0,
            session_pkg_wakeups: 0,
            wakeup_window,
            pkg_wakeup_window,
            last_seen: now,
            disk_read_bytes: sample.disk_read_bytes,
            disk_write_bytes: sample.disk_write_bytes,
            session_disk_read: 0,
            session_disk_write: 0,
            disk_prev: (sample.disk_read_bytes, sample.disk_write_bytes, now),
            disk_rates: (0.0, 0.0),
            net_rx_bytes: 0,
            net_tx_bytes: 0,
            session_net_rx: 0,
            session_net_tx: 0,
            net_prev: None,
            net_rates: (0.0, 0.0),
            net_sockets_seeded: false,
            net_last_poll_at: now,
            net_last_active_at: now,
            net_sockets_prev: HashMap::new(),
            transient_fast_skeys: HashMap::new(),
            transient_fast_weights: HashMap::new(),
            net_endpoints: HashMap::new(),
            evicted_endpoint_bytes: (0, 0),
            evicted_endpoint_count: 0,
            phys_mem_bytes: sample.phys_mem_bytes,
            peak_mem_bytes: sample.peak_mem_bytes.max(sample.phys_mem_bytes),
            pageins: sample.pageins,
            session_pageins: 0,
            session_cpu_ns: 0,
            mem_window,
        }
    }

    fn record_fast_sockets(&mut self, fast_socks: &[FastSocketTuple]) {
        for s in fast_socks {
            let skey = (s.proto, s.local_port, s.remote_ip, s.remote_port);
            let port_bucket = if s.remote_ip.is_loopback() && s.remote_port >= 49_152 {
                0
            } else {
                s.remote_port
            };
            let ekey = (s.remote_ip, port_bucket, s.scope_iface.clone());
            self.transient_fast_skeys
                .entry(skey)
                .or_insert_with(|| ekey.clone());
            let w = self.transient_fast_weights.entry(ekey).or_insert(0);
            *w = w.saturating_add(1);
        }
    }

    /// Sets the network baseline of a process that is seen for the first
    /// time (or has been replaced by another under its pid).
    ///
    /// `counters` are its totals in the current snapshot, if it is listed.
    /// A process that a snapshot does not list has nothing open, so its
    /// baseline is zero and what it sends from now on is this session's.
    /// Without any snapshot (`has_snapshot` false) no baseline is set: the
    /// first counters that arrive become it.
    #[allow(clippy::too_many_arguments)]
    fn seed_net(
        &mut self,
        counters: Option<(u64, u64)>,
        has_snapshot: bool,
        socks: Option<&[ProcSocketSample]>,
        unbound: &[ProcSocketSample],
        fast_socks: &[FastSocketTuple],
        read_at: Instant,
        now: Instant,
    ) {
        if let Some((rx, tx)) = counters {
            self.net_rx_bytes = rx;
            self.net_tx_bytes = tx;
            self.net_prev = Some((rx, tx, read_at));
        } else if has_snapshot {
            self.net_prev = Some((0, 0, read_at));
        }
        match socks {
            Some(socks) => self.seed_net_sockets(socks, unbound, fast_socks, now),
            None if !fast_socks.is_empty() => self.record_fast_sockets(fast_socks),
            None => {}
        }
    }

    /// Takes the sockets of a snapshot as the baseline: what they have
    /// carried so far is not traffic of this session. `unbound` are the
    /// sockets without a remote address.
    fn seed_net_sockets(
        &mut self,
        socks: &[ProcSocketSample],
        unbound: &[ProcSocketSample],
        fast_socks: &[FastSocketTuple],
        now: Instant,
    ) {
        self.net_sockets_prev.clear();
        for s in socks.iter().chain(unbound) {
            self.net_sockets_prev.insert(
                (s.proto, s.local_port, s.remote_ip, s.remote_port),
                (s.rx_bytes, s.tx_bytes),
            );
        }
        self.transient_fast_skeys.clear();
        self.transient_fast_weights.clear();
        self.record_fast_sockets(fast_socks);
        self.net_sockets_seeded = true;
        self.net_last_poll_at = now;
        self.net_last_active_at = now;
    }

    fn decay_idle_endpoints(&mut self, now: Instant) {
        if now.duration_since(self.net_last_active_at).as_secs_f64() > NET_COUNTERS_IDLE_SECS {
            for ep in self.net_endpoints.values_mut() {
                ep.rates = (0.0, 0.0);
            }
        }
    }

    /// Accounts for the sockets of one snapshot. `unbound` are the sockets
    /// without a remote address. `snapshot_dt_s` is the time between this
    /// snapshot and the one before it, when the caller stamps its snapshots:
    /// the bytes that are new in this snapshot were carried in that time,
    /// whenever the tick that brings them happens to run.
    #[allow(clippy::too_many_arguments)]
    fn update_net_sockets(
        &mut self,
        socks: &[ProcSocketSample],
        unbound: &[ProcSocketSample],
        fast_socks: &[FastSocketTuple],
        proc_delta: (u64, u64),
        now: Instant,
        net_fresh: bool,
        snapshot_dt_s: Option<f64>,
        stamped: bool,
    ) {
        self.record_fast_sockets(fast_socks);
        if !net_fresh {
            self.decay_idle_endpoints(now);
            return;
        }
        let raw_dt = now.duration_since(self.net_last_poll_at).as_secs_f64();
        let all_idle = self.net_endpoints.values().all(|e| e.rates == (0.0, 0.0));
        let dt_s = if let Some(dt) = snapshot_dt_s {
            dt
        } else if !stamped && all_idle && raw_dt > NET_COUNTERS_IDLE_SECS {
            NET_COUNTERS_REFRESH.as_secs_f64()
        } else {
            raw_dt
        }
        .max(0.01);
        let mut next_prev = HashMap::with_capacity(socks.len() + unbound.len());
        let mut deltas: HashMap<EndpointIpKey, (u64, u64)> = HashMap::new();
        let mut sock_sum_rx = 0u64;
        let mut sock_sum_tx = 0u64;

        for s in socks.iter().chain(unbound) {
            let skey = (s.proto, s.local_port, s.remote_ip, s.remote_port);
            let (d_rx, d_tx) = match self.net_sockets_prev.get(&skey) {
                Some(&(prx, ptx)) if s.rx_bytes >= prx && s.tx_bytes >= ptx => {
                    (s.rx_bytes - prx, s.tx_bytes - ptx)
                }
                _ => (s.rx_bytes, s.tx_bytes),
            };
            next_prev.insert(skey, (s.rx_bytes, s.tx_bytes));
            if d_rx > 0 || d_tx > 0 {
                sock_sum_rx = sock_sum_rx.saturating_add(d_rx);
                sock_sum_tx = sock_sum_tx.saturating_add(d_tx);
                if s.remote_ip.is_unspecified() {
                    // An unbound socket: its bytes are accounted for (they
                    // are not those of a connection that closed, which is
                    // what the remainder below is taken to be) but belong to
                    // no host. They stay in the process total and show up
                    // in its "Other Hosts" row.
                    continue;
                }
                let port_bucket = if s.remote_ip.is_loopback() && s.remote_port >= 49_152 {
                    0
                } else {
                    s.remote_port
                };
                let ekey = (s.remote_ip, port_bucket, s.scope_iface.clone());
                let d = deltas.entry(ekey).or_insert((0, 0));
                d.0 = d.0.saturating_add(d_rx);
                d.1 = d.1.saturating_add(d_tx);
            }
        }

        // Rescue bytes from short-lived sockets caught by 250 ms XNU `PROC_PIDFDSOCKETINFO`
        // that opened and closed before the 2-second `nettop` pass ran.
        let orphan_rx = proc_delta.0.saturating_sub(sock_sum_rx);
        let orphan_tx = proc_delta.1.saturating_sub(sock_sum_tx);
        if (orphan_rx > 0 || orphan_tx > 0) && !self.transient_fast_skeys.is_empty() {
            let mut closed_weights: HashMap<EndpointIpKey, u32> = HashMap::new();
            for (skey, ekey) in &self.transient_fast_skeys {
                if !next_prev.contains_key(skey) {
                    let w = self.transient_fast_weights.get(ekey).copied().unwrap_or(1);
                    let entry = closed_weights.entry(ekey.clone()).or_insert(0);
                    *entry = entry.saturating_add(w.max(1));
                }
            }
            if closed_weights.is_empty() && sock_sum_rx == 0 && sock_sum_tx == 0 {
                closed_weights = self.transient_fast_weights.clone();
            }
            // Prefer non-loopback remote endpoints over persistent localhost IPC sockets
            let has_non_loopback = closed_weights.keys().any(|(ip, _, _)| !ip.is_loopback());
            if has_non_loopback {
                closed_weights.retain(|(ip, _, _), _| !ip.is_loopback());
            }
            let total_w: u64 = closed_weights.values().map(|&w| w as u64).sum();
            if total_w > 0 {
                let mut candidates: Vec<(EndpointIpKey, u32)> =
                    closed_weights.into_iter().collect();
                candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                let mut rem_rx = orphan_rx;
                let mut rem_tx = orphan_tx;
                let n = candidates.len();
                for (idx, (ekey, w)) in candidates.into_iter().enumerate() {
                    let (share_rx, share_tx) = if idx + 1 == n {
                        (rem_rx, rem_tx)
                    } else {
                        let srx = ((orphan_rx as u128 * w as u128) / total_w as u128) as u64;
                        let stx = ((orphan_tx as u128 * w as u128) / total_w as u128) as u64;
                        rem_rx = rem_rx.saturating_sub(srx);
                        rem_tx = rem_tx.saturating_sub(stx);
                        (srx, stx)
                    };
                    if share_rx > 0 || share_tx > 0 {
                        let d = deltas.entry(ekey).or_insert((0, 0));
                        d.0 = d.0.saturating_add(share_rx);
                        d.1 = d.1.saturating_add(share_tx);
                    }
                }
            }
        }

        self.transient_fast_skeys.clear();
        self.transient_fast_weights.clear();
        self.record_fast_sockets(fast_socks);

        let sockets_changed = next_prev != self.net_sockets_prev || !deltas.is_empty();
        self.net_sockets_prev = next_prev;

        if !deltas.is_empty() {
            self.net_last_poll_at = now;
            self.net_last_active_at = now;
            for ep in self.net_endpoints.values_mut() {
                ep.rates = (0.0, 0.0);
            }
            for (ekey, (d_rx, d_tx)) in deltas {
                let ep = self
                    .net_endpoints
                    .entry(ekey)
                    .or_insert_with(|| TrackedEndpoint {
                        session_rx: 0,
                        session_tx: 0,
                        rates: (0.0, 0.0),
                    });
                ep.session_rx = ep.session_rx.saturating_add(d_rx);
                ep.session_tx = ep.session_tx.saturating_add(d_tx);
                ep.rates = (d_rx as f64 / dt_s, d_tx as f64 / dt_s);
            }
        } else {
            if stamped || sockets_changed {
                self.net_last_poll_at = now;
            }
            self.decay_idle_endpoints(now);
        }

        if self.net_endpoints.len() > MAX_TRACKED_ENDPOINTS_PER_PID {
            let mut order: Vec<(EndpointIpKey, bool, u64)> = self
                .net_endpoints
                .iter()
                .map(|(k, ep)| {
                    (
                        k.clone(),
                        ep.rates != (0.0, 0.0),
                        ep.session_rx.saturating_add(ep.session_tx),
                    )
                })
                .collect();
            order.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
            let to_drop = order.len().saturating_sub(KEEP_TRACKED_ENDPOINTS_PER_PID);
            for (k, _, _) in order.into_iter().take(to_drop) {
                if let Some(removed) = self.net_endpoints.remove(&k) {
                    self.evicted_endpoint_bytes.0 = self
                        .evicted_endpoint_bytes
                        .0
                        .saturating_add(removed.session_rx);
                    self.evicted_endpoint_bytes.1 = self
                        .evicted_endpoint_bytes
                        .1
                        .saturating_add(removed.session_tx);
                    self.evicted_endpoint_count = self.evicted_endpoint_count.saturating_add(1);
                }
            }
        }
    }

    fn build_net_endpoints(&self, alive: bool, dns: Option<&DnsResolver>) -> Vec<NetEndpoint> {
        let live_rx_bps = if alive { self.net_rates.0 } else { 0.0 };
        let live_tx_bps = if alive { self.net_rates.1 } else { 0.0 };
        let has_proc_net = self.session_net_rx > 0
            || self.session_net_tx > 0
            || (live_rx_bps + live_tx_bps) >= 1.0;
        if self.net_endpoints.is_empty() && self.evicted_endpoint_count == 0 && !has_proc_net {
            return Vec::new();
        }
        let resolver = dns.unwrap_or_else(|| DnsResolver::global());
        let mut by_host: HashMap<String, NetEndpoint> =
            HashMap::with_capacity(self.net_endpoints.len());

        let mut sum_ep_rx = self.evicted_endpoint_bytes.0;
        let mut sum_ep_tx = self.evicted_endpoint_bytes.1;
        let mut sum_ep_rx_bps = 0.0f64;
        let mut sum_ep_tx_bps = 0.0f64;

        for ((ip, port, scope), ep) in &self.net_endpoints {
            if ep.session_rx == 0 && ep.session_tx == 0 && ep.rates == (0.0, 0.0) {
                continue;
            }
            sum_ep_rx = sum_ep_rx.saturating_add(ep.session_rx);
            sum_ep_tx = sum_ep_tx.saturating_add(ep.session_tx);
            if alive {
                sum_ep_rx_bps += ep.rates.0;
                sum_ep_tx_bps += ep.rates.1;
            }
            let host = resolver.resolve_label_for_domains(*ip, scope, *port, &self.argv_domains);
            let entry = by_host.entry(host.clone()).or_insert_with(|| NetEndpoint {
                host,
                ..Default::default()
            });
            if alive {
                entry.rx_bps += ep.rates.0;
                entry.tx_bps += ep.rates.1;
            }
            entry.session_rx_bytes = entry.session_rx_bytes.saturating_add(ep.session_rx);
            entry.session_tx_bytes = entry.session_tx_bytes.saturating_add(ep.session_tx);
        }

        let rem_rx = self.session_net_rx.saturating_sub(sum_ep_rx);
        let rem_tx = self.session_net_tx.saturating_sub(sum_ep_tx);
        let raw_rem_rx_bps = (live_rx_bps - sum_ep_rx_bps).max(0.0);
        let raw_rem_tx_bps = (live_tx_bps - sum_ep_tx_bps).max(0.0);
        let rem_rx_bps = if raw_rem_rx_bps >= 1.0 {
            raw_rem_rx_bps
        } else {
            0.0
        };
        let rem_tx_bps = if raw_rem_tx_bps >= 1.0 {
            raw_rem_tx_bps
        } else {
            0.0
        };

        let mut other = by_host
            .remove(OTHER_HOSTS_LABEL)
            .unwrap_or_else(|| NetEndpoint {
                host: OTHER_HOSTS_LABEL.to_string(),
                ..Default::default()
            });
        other.rx_bps += rem_rx_bps;
        other.tx_bps += rem_tx_bps;
        other.session_rx_bytes = other
            .session_rx_bytes
            .saturating_add(self.evicted_endpoint_bytes.0)
            .saturating_add(rem_rx);
        other.session_tx_bytes = other
            .session_tx_bytes
            .saturating_add(self.evicted_endpoint_bytes.1)
            .saturating_add(rem_tx);

        let all: Vec<NetEndpoint> = by_host.into_values().collect();
        let max_keep = MAX_REPORTED_ENDPOINTS_PER_SIDE * 2;
        let mut kept = if all.len() <= max_keep {
            all
        } else {
            let mut by_tot: Vec<usize> = (0..all.len()).collect();
            by_tot.sort_unstable_by(|&i, &j| {
                let ti = all[i]
                    .session_rx_bytes
                    .saturating_add(all[i].session_tx_bytes);
                let tj = all[j]
                    .session_rx_bytes
                    .saturating_add(all[j].session_tx_bytes);
                tj.cmp(&ti).then_with(|| all[i].host.cmp(&all[j].host))
            });
            let mut by_rate: Vec<usize> = (0..all.len()).collect();
            by_rate.sort_unstable_by(|&i, &j| {
                let ri = all[i].rx_bps + all[i].tx_bps;
                let rj = all[j].rx_bps + all[j].tx_bps;
                rj.total_cmp(&ri)
                    .then_with(|| all[i].host.cmp(&all[j].host))
            });

            let mut keep_idx: HashSet<usize> = HashSet::with_capacity(max_keep);
            for idx in by_tot
                .into_iter()
                .take(MAX_REPORTED_ENDPOINTS_PER_SIDE)
                .chain(by_rate.into_iter().take(MAX_REPORTED_ENDPOINTS_PER_SIDE))
            {
                keep_idx.insert(idx);
            }

            let mut out = Vec::with_capacity(keep_idx.len() + 1);
            for (idx, ep) in all.into_iter().enumerate() {
                if keep_idx.contains(&idx) {
                    out.push(ep);
                } else {
                    other.rx_bps += ep.rx_bps;
                    other.tx_bps += ep.tx_bps;
                    other.session_rx_bytes =
                        other.session_rx_bytes.saturating_add(ep.session_rx_bytes);
                    other.session_tx_bytes =
                        other.session_tx_bytes.saturating_add(ep.session_tx_bytes);
                }
            }
            out
        };

        kept.sort_unstable_by(|a, b| {
            let a_tot = a.session_rx_bytes.saturating_add(a.session_tx_bytes);
            let b_tot = b.session_rx_bytes.saturating_add(b.session_tx_bytes);
            let a_rate = a.rx_bps + a.tx_bps;
            let b_rate = b.rx_bps + b.tx_bps;
            b_tot
                .cmp(&a_tot)
                .then_with(|| b_rate.total_cmp(&a_rate))
                .then_with(|| a.host.cmp(&b.host))
        });

        if other.session_rx_bytes > 0
            || other.session_tx_bytes > 0
            || other.rx_bps + other.tx_bps > 0.0
        {
            kept.push(other);
        }
        kept
    }

    fn total_session_nj(&self) -> u64 {
        self.session_nj + self.session_gpu_nj + self.session_dram_nj + self.session_ssd_nj
    }

    fn to_process_power(
        &self,
        pid: i32,
        alive: bool,
        root: (i32, String),
        win_ctx: Option<&WindowContext>,
        // `None`: no per-host breakdown. `Some(None)`: the global resolver.
        endpoints: Option<Option<&DnsResolver>>,
    ) -> ProcessPower {
        let cpu_w = if alive { self.window.power_w() } else { 0.0 };
        let pcpu_w = if alive {
            self.p_window.power_w().min(cpu_w)
        } else {
            0.0
        };
        let ecpu_w = if alive {
            (cpu_w - pcpu_w).max(0.0)
        } else {
            0.0
        };
        let gpu_w = if alive {
            self.gpu_window.power_w()
        } else {
            0.0
        };
        let dram_w = if alive {
            self.dram_window.power_w()
        } else {
            0.0
        };
        let ssd_w = if alive {
            self.ssd_window.power_w()
        } else {
            0.0
        };
        let (gui_app_name, window_title, window_count) = match win_ctx {
            Some(w) => (
                w.owner_name.clone(),
                w.primary_title.clone(),
                w.window_count,
            ),
            None => (String::new(), String::new(), 0),
        };
        ProcessPower {
            pid,
            name: self.name.clone(),
            power_w: cpu_w + gpu_w + dram_w + ssd_w,
            energy_mj: self.total_session_nj() as f64 / 1e6,
            alive,
            disk_read_bytes: self.disk_read_bytes,
            disk_write_bytes: self.disk_write_bytes,
            phys_mem_bytes: self.phys_mem_bytes,
            net_rx_bytes: self.net_rx_bytes,
            net_tx_bytes: self.net_tx_bytes,
            start_abstime: self.start_abstime,
            session_disk_read_bytes: self.session_disk_read,
            session_disk_write_bytes: self.session_disk_write,
            session_net_rx_bytes: self.session_net_rx,
            session_net_tx_bytes: self.session_net_tx,
            disk_read_bps: if alive { self.disk_rates.0 } else { 0.0 },
            disk_write_bps: if alive { self.disk_rates.1 } else { 0.0 },
            net_rx_bps: if alive { self.net_rates.0 } else { 0.0 },
            net_tx_bps: if alive { self.net_rates.1 } else { 0.0 },
            session_wakeups: self.session_wakeups,
            wakeups_per_sec: if alive {
                self.wakeup_window.rate_per_sec()
            } else {
                0.0
            },
            session_pkg_wakeups: self.session_pkg_wakeups,
            pkg_wakeups_per_sec: if alive {
                self.pkg_wakeup_window.rate_per_sec()
            } else {
                0.0
            },
            ppid: self.ppid,
            group_root_pid: root.0,
            group_root_name: root.1,
            context: self.context.clone(),
            window_title,
            gui_app_name,
            window_count,
            cpu_power_w: cpu_w,
            cpu_energy_mj: self.session_nj as f64 / 1e6,
            pcpu_power_w: pcpu_w,
            pcpu_energy_mj: self.session_p_nj as f64 / 1e6,
            ecpu_power_w: ecpu_w,
            ecpu_energy_mj: self.session_e_nj as f64 / 1e6,
            gpu_power_w: gpu_w,
            gpu_energy_mj: self.session_gpu_nj as f64 / 1e6,
            dram_power_w: dram_w,
            dram_energy_mj: self.session_dram_nj as f64 / 1e6,
            ssd_power_w: ssd_w,
            ssd_energy_mj: self.session_ssd_nj as f64 / 1e6,
            mem_delta_bps: if alive {
                self.mem_window.signed_rate_per_sec()
            } else {
                0.0
            },
            peak_mem_bytes: self.peak_mem_bytes,
            session_pageins: self.session_pageins,
            session_cpu_ns: self.session_cpu_ns,
            net_endpoints: endpoints
                .map(|dns| self.build_net_endpoints(alive, dns))
                .unwrap_or_default(),
        }
    }
}

/// Deterministic negative group ID (`< -10_000`) for `launchd`-spawned `/System/`
/// XPC / `.appex` worker pools (e.g. 250 `LegacyImporterHost` or `mdworker_shared`
/// sandboxes) so they fold into one collapsible pool without ever colliding with
/// real positive PIDs or merging user CLI processes.
pub fn system_pool_group_id(name: &str) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in name.as_bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    -((h & 0x3fff_ffff) as i32) - 10_000
}

/// Builds canonical `(root_pid, display_name)` per outermost `.app` bundle so
/// `launchd`-spawned sub-binaries inside the same `.app` (`ShipIt`, `Autoupdate`,
/// `.appex` extensions, `chrome_crashpad_handler`, `Dock` XPCs) fold into their
/// owning application rather than floating as disconnected top-level rows.
fn build_bundle_roots(
    known: &HashMap<i32, Tracked>,
    scan: &ProcessScan,
) -> HashMap<String, (i32, String)> {
    let mut main_by_bundle: HashMap<String, (bool, i32, String, bool)> = HashMap::new();
    let mut counts: HashMap<String, (usize, String)> = HashMap::new();

    for (&pid, tr) in known {
        let Some((ref bpath, ref bstem, is_main)) = tr.outer_bundle else {
            continue;
        };
        let entry = counts
            .entry(bpath.clone())
            .or_insert_with(|| (0, bstem.clone()));
        entry.0 += 1;

        if is_main {
            let alive = scan.contains_key(&pid);
            let replace = match main_by_bundle.get(bpath) {
                None => true,
                Some((prev_alive, prev_pid, _, _)) => {
                    (alive && !*prev_alive) || (alive == *prev_alive && pid < *prev_pid)
                }
            };
            if replace {
                main_by_bundle.insert(bpath.clone(), (alive, pid, tr.name.clone(), tr.system_pool));
            }
        }
    }

    let mut out = HashMap::with_capacity(counts.len());
    for (bpath, (cnt, bstem)) in counts {
        if let Some((_, main_pid, main_name, is_sys)) = main_by_bundle.remove(&bpath) {
            let root_id = if is_sys {
                system_pool_group_id(&main_name)
            } else {
                main_pid
            };
            out.insert(bpath, (root_id, main_name));
        } else if cnt >= 2 {
            out.insert(bpath.clone(), (system_pool_group_id(&bpath), bstem));
        }
    }
    out
}

/// Walks `ppid` upward through `known` to find the causal application/job root:
/// - Non-shell commands spawned under an interactive shell (`zsh`, `bash`, `tmux`, etc.)
///   stop before the shell (`stopped_at_shell = true`) so independent terminal jobs
///   (e.g. two `macpow` runs) never merge.
/// - Interactive shells themselves (`zsh`, `-zsh`) walk past `login` wrappers (falling
///   back to `rpid` when `login` is `uid = 0`) so idle terminal shells fold into
///   `Terminal` / `Cursor` / `Zed`.
/// - `launchd`-spawned helpers inside an `.app` bundle fold into their outer `.app`,
///   detached `cursor-agent` daemons fold into a `cursor-agent` pool, and system
///   XPC / `.appex` / daemon pools fold by causal system service root.
fn resolve_tree_root(
    pid: i32,
    known: &HashMap<i32, Tracked>,
    bundle_roots: &HashMap<String, (i32, String)>,
) -> (i32, String) {
    let Some(start) = known.get(&pid) else {
        return (pid, String::new());
    };
    let self_pid = std::process::id() as i32;
    let start_is_shell = is_session_boundary(&start.name);
    let mut cur_pid = pid;
    let mut cur_name = &start.name;
    let mut cur_ppid = start.ppid;
    let mut cur_rpid = start.rpid;
    let mut visited = [0i32; 16];
    let mut depth = 0usize;
    let mut stopped_at_shell = false;

    while depth < visited.len() {
        // Never fold the active `macpow` process itself under its launcher
        // (`cargo run`, `python3`, wrapper scripts), while still folding
        // subprocesses spawned *by* `macpow` (`nettop`) up into `macpow`.
        if cur_pid == self_pid {
            stopped_at_shell = true;
            break;
        }
        let next_pid = if cur_ppid > 1 && cur_ppid != cur_pid && known.contains_key(&cur_ppid) {
            Some(cur_ppid)
        } else if start_is_shell
            && cur_rpid > 1
            && cur_rpid != cur_pid
            && known.contains_key(&cur_rpid)
        {
            Some(cur_rpid)
        } else {
            None
        };
        let Some(npid) = next_pid else {
            break;
        };
        if visited[..depth].contains(&npid) {
            break;
        }
        let Some(parent) = known.get(&npid) else {
            break;
        };
        if !start_is_shell && is_session_boundary(&parent.name) {
            stopped_at_shell = true;
            break;
        }
        visited[depth] = cur_pid;
        depth += 1;
        cur_pid = npid;
        cur_name = &parent.name;
        cur_ppid = parent.ppid;
        cur_rpid = parent.rpid;
    }

    if !stopped_at_shell {
        if let Some(root_tr) = known.get(&cur_pid) {
            if let Some((ref bpath, _, _)) = root_tr.outer_bundle {
                if let Some(broot) = bundle_roots.get(bpath) {
                    return broot.clone();
                }
            }
            if root_tr.name == "cursor-agent" && cur_ppid <= 1 {
                return (
                    system_pool_group_id("cursor-agent"),
                    "cursor-agent".to_string(),
                );
            }
            if root_tr.system_pool {
                return (system_pool_group_id(cur_name), cur_name.clone());
            }
        }
    }
    (cur_pid, cur_name.clone())
}

/// Result of one [`ProcessTracker::update`].
#[derive(Debug, Default)]
pub struct ProcessReport {
    /// Top processes by session energy, highest first.
    pub processes: Vec<ProcessPower>,
    /// Union of top processes across CPU energy/power, Disk I/O, Network I/O,
    /// Wakeups, and memory footprint so switching UI modes/slices never misses a process.
    pub candidates: Vec<ProcessPower>,
    /// Power of all tracked processes together: their energy over the last
    /// [`POWER_WINDOW`] divided by that whole window.
    pub total_power_w: f32,
    /// Energy of all tracked processes since the tracker started. Never
    /// decreases, also not when exited processes are forgotten.
    pub total_energy_mj: f64,
    /// Combined disk throughput (`read + write`, B/s) across alive tracked processes.
    pub total_disk_bps: f64,
    /// Monotonic session disk bytes (`read + write`) across all tracked processes.
    pub total_disk_bytes: u64,
    /// Combined network throughput (`rx + tx`, B/s) across alive tracked processes.
    pub total_net_bps: f64,
    /// Monotonic session network bytes (`rx + tx`) across all tracked processes.
    pub total_net_bytes: u64,
    /// Combined package idle wakeups/s across tracked processes.
    pub total_wakeups_per_sec: f64,
    /// Monotonic session package idle wakeups across all tracked processes.
    pub total_wakeups: u64,
    /// Sum of physical footprint across alive tracked processes.
    pub total_mem_bytes: u64,
    /// Sum of signed SMA footprint delta rates across alive tracked processes.
    pub total_mem_delta_bps: f64,
}

/// Optional hardware context passed into [`ProcessTracker::update_full`] so CPU,
/// GPU (including `WindowServer` & system AGX clients), DRAM, SSD, and unreadable
/// kernel/root remainders are calibrated to measured Apple Silicon hardware rails.
#[derive(Default)]
pub struct ProcessHwContext<'a> {
    pub gpu_clients: Option<&'a HashMap<i32, (String, u64)>>,
    pub windows: Option<&'a HashMap<i32, WindowContext>>,
    /// Sockets with a remote address of the network snapshot, by pid.
    pub net_sockets: Option<&'a HashMap<i32, Vec<ProcSocketSample>>>,
    /// Sockets without a remote address of the same snapshot
    /// (`ProcNetSnapshot::unbound`). Only read together with `net_sockets`.
    pub net_unbound: Option<&'a HashMap<i32, Vec<ProcSocketSample>>>,
    pub fast_sockets: Option<&'a HashMap<i32, Vec<FastSocketTuple>>>,
    /// When the network snapshot passed along (the counters `net` of
    /// `update_full`, `net_sockets`, `net_unbound`) was taken.
    ///
    /// `None` together with empty counters and no sockets means that no
    /// snapshot has been taken yet. The tracker then sets no network
    /// baseline: a process whose counters are not known cannot be assumed to
    /// be at zero, or the first real snapshot would count everything its
    /// open connections have ever carried as traffic of this session.
    pub net_stamp: Option<Instant>,
    pub dns: Option<&'a DnsResolver>,
    /// Leave `ProcessPower::net_endpoints` empty and ask the resolver nothing.
    /// For a front end that does not show traffic per host: naming the hosts
    /// is what sends DNS lookups (see `SamplerOptions::process_net_endpoints`).
    pub skip_net_endpoints: bool,
    pub soc_cpu_w: f32,
    pub soc_gpu_w: f32,
    pub soc_dram_w: f32,
    pub ssd_w: f32,
    pub total_busy_cores: f64,
    pub mem_used_bytes: u64,
    pub unreadable_count: u32,
    /// When the scan passed along began, on the clock of
    /// `ProcessSample::start_abstime` (`ProcessScanner::scan_began_abstime`).
    ///
    /// With it the tracker can tell a process that started since the scan
    /// before from one that is merely seen for the first time. All that a
    /// process of the first kind has used belongs to the session, so it is
    /// tracked from its birth; without this, like any other newcomer, it
    /// would be tracked from the counters it is first seen with, and what it
    /// used before that (all of it, for a process that lives for less than
    /// two scans) would be nobody's. `None`: every newcomer is tracked from
    /// first sight.
    pub scan_abstime: Option<u64>,
}

impl<'a> ProcessHwContext<'a> {
    /// Fills in the network fields from the snapshot last published and the
    /// time it was read at (`None`: none has been read yet, and `snapshot`
    /// is still the empty placeholder). Pass `snapshot.totals` as the
    /// counters of the same `update_full`.
    ///
    /// Before the first snapshot nothing is passed on, not even an empty
    /// socket list: an empty list says "this process has no connection",
    /// which is not known yet. `with_sockets` is whether the per-host
    /// breakdown is wanted at all.
    pub fn with_net_snapshot(
        mut self,
        snapshot: &'a crate::io_counters::ProcNetSnapshot,
        read_at: Option<Instant>,
        with_sockets: bool,
    ) -> Self {
        self.net_stamp = read_at;
        if with_sockets && read_at.is_some() {
            self.net_sockets = Some(&snapshot.sockets);
            self.net_unbound = Some(&snapshot.unbound);
        } else {
            self.net_sockets = None;
            self.net_unbound = None;
        }
        self
    }
}

/// Turns successive process scans into per-process power, disk, network, and wakeup accounting.
#[derive(Default)]
pub struct ProcessTracker {
    known: HashMap<i32, Tracked>,
    /// Every delta ever attributed, summed. Kept apart from `known` so that
    /// forgetting a process cannot lower the total.
    session_nj: u64,
    session_disk_bytes: u64,
    session_net_bytes: u64,
    session_wakeups: u64,
    last_update: Option<Instant>,
    /// `ProcessHwContext::scan_abstime` of the update before.
    last_scan_abstime: Option<u64>,
    last_net_stamp: Option<Instant>,
    window: EnergyWindow,
    wakeup_window: EnergyWindow,
}

impl ProcessTracker {
    /// Accounts for one scan taken at `now` (without per-process network counters).
    pub fn update(&mut self, scan: &ProcessScan, now: Instant) -> ProcessReport {
        self.update_with_net(scan, &HashMap::new(), now)
    }

    /// Accounts for one scan and optional `nettop` per-process byte counters at `now`.
    pub fn update_with_net(
        &mut self,
        scan: &ProcessScan,
        net: &HashMap<i32, (u64, u64)>,
        now: Instant,
    ) -> ProcessReport {
        self.update_full(scan, net, ProcessHwContext::default(), now)
    }

    /// Returns PIDs in `scan` that are newly spawned, consumed CPU/wakeups since the
    /// previous tick, or have network history — skipping hundreds of idle system pool
    /// processes (`LegacyImporterHost`, `CGPDFService`) so the 250 ms XNU socket scan
    /// completes in `< 1 ms`.
    pub fn fast_socket_candidate_pids(&self, scan: &ProcessScan) -> Vec<i32> {
        let mut out = Vec::new();
        for (&pid, sample) in scan {
            if pid <= 0 {
                continue;
            }
            let active = match self.known.get(&pid) {
                None => !sample.system_pool || !sample.argv_domains.is_empty(),
                Some(tr) => {
                    sample.cpu_time_ns > tr.cpu_time_ns
                        || sample.energy_nj > tr.energy_nj
                        || sample.interrupt_wkups > tr.interrupt_wkups
                        || tr.session_net_rx > 0
                        || tr.session_net_tx > 0
                        || tr.net_rates != (0.0, 0.0)
                        || !tr.net_sockets_prev.is_empty()
                        || !tr.transient_fast_skeys.is_empty()
                        || !tr.argv_domains.is_empty()
                }
            };
            if active {
                out.push(pid);
            }
        }
        out
    }

    /// Full process accounting with GPU time (`AGXDeviceUserClient`), SSD share,
    /// SMA memory delta rate, and window/workspace context.
    pub fn update_full(
        &mut self,
        scan: &ProcessScan,
        net: &HashMap<i32, (u64, u64)>,
        hw: ProcessHwContext<'_>,
        now: Instant,
    ) -> ProcessReport {
        // The tick this update accounts for runs from the update before to
        // `now`. (The first update has no tick: it only sets baselines.)
        let tick_start = self.last_update.unwrap_or(now);
        let tick_dt_s = now.duration_since(tick_start).as_secs_f64();
        self.last_update = Some(now);
        // A process that started after the scan before began was born in
        // this tick (see `ProcessHwContext::scan_abstime`). One that started
        // while that scan ran is either known from it or counts as born now.
        let prev_scan_abstime = std::mem::replace(&mut self.last_scan_abstime, hw.scan_abstime);
        let born_this_tick = |sample: &ProcessSample| {
            hw.scan_abstime.is_some()
                && prev_scan_abstime.is_some_and(|prev| sample.start_abstime > prev)
        };
        let prev_net_stamp = self.last_net_stamp;
        let net_fresh = match hw.net_stamp {
            Some(stamp) => {
                let changed = self.last_net_stamp != Some(stamp);
                self.last_net_stamp = Some(stamp);
                changed
            }
            None => true,
        };
        // Whether this update carries a network snapshot at all. Before the
        // first one (the sampler's `nettop` thread has not answered yet)
        // nothing is known about any process's counters.
        let has_net_snapshot =
            hw.net_stamp.is_some() || hw.net_sockets.is_some() || !net.is_empty();
        // The time a fresh, stamped snapshot covers: since the one before.
        let net_snapshot_dt_s = match (hw.net_stamp, prev_net_stamp) {
            (Some(cur), Some(prev)) if cur > prev => Some(cur.duration_since(prev).as_secs_f64()),
            _ => None,
        };
        // When the counters of this update were read.
        let net_read_at = hw.net_stamp.unwrap_or(now);
        let no_sockets: &[ProcSocketSample] = &[];
        let unbound_of = |pid: i32| -> &[ProcSocketSample] {
            hw.net_unbound
                .and_then(|map| map.get(&pid))
                .map_or(no_sockets, Vec::as_slice)
        };

        let mut cpu_deltas: Vec<(i32, u64, u64, u64)> = Vec::new();
        let mut gpu_deltas: Vec<(i32, u64)> = Vec::new();
        let mut disk_deltas: Vec<(i32, u64)> = Vec::new();
        // Processes whose tracking starts (or starts over) with this update.
        // Their baseline is `now`: nothing of this tick is theirs.
        let mut tracked_from_now: HashSet<i32> = HashSet::new();

        for (&pid, sample) in scan {
            let fast_socks: &[FastSocketTuple] = hw
                .fast_sockets
                .and_then(|fmap| fmap.get(&pid))
                .map_or(&[], Vec::as_slice);
            let inherited_domains = if sample.argv_domains.is_empty() && sample.ppid > 1 {
                scan.get(&sample.ppid)
                    .filter(|p| !p.argv_domains.is_empty())
                    .map(|p| p.argv_domains.clone())
            } else {
                None
            };

            let newborn = born_this_tick(sample);
            let tracked = match self.known.entry(pid) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    // A newborn is tracked from its birth, with windows that
                    // begin with the tick it was born in; the rest of the
                    // loop body then books all it has used on this tick.
                    let mut tr = if newborn {
                        Tracked::new(&sample.at_birth(), tick_start)
                    } else {
                        Tracked::new(sample, now)
                    };
                    if tr.argv_domains.is_empty() {
                        if let Some(doms) = inherited_domains.clone() {
                            tr.argv_domains = doms;
                        }
                    }
                    if let Some(dns) = hw.dns {
                        dns.hint_domains(&tr.argv_domains);
                    }
                    tr.seed_net(
                        net.get(&pid).copied(),
                        has_net_snapshot,
                        hw.net_sockets
                            .map(|smap| smap.get(&pid).map_or(no_sockets, Vec::as_slice)),
                        unbound_of(pid),
                        fast_socks,
                        net_read_at,
                        now,
                    );
                    if let Some(gmap) = hw.gpu_clients {
                        tr.gpu_time_ns = gmap.get(&pid).map(|(_, ns)| *ns);
                    }
                    if !newborn {
                        entry.insert(tr);
                        tracked_from_now.insert(pid);
                        continue;
                    }
                    tr.gpu_time_ns = tr.gpu_time_ns.map(|_| 0);
                    entry.insert(tr)
                }
            };
            let start_changed = sample.start_abstime != 0
                && tracked.start_abstime != 0
                && sample.start_abstime != tracked.start_abstime;
            if start_changed || tracked.name != sample.name || sample.energy_nj < tracked.energy_nj
            {
                // A pid taken over by a process born in this tick is a
                // newborn like any other. The same process under a new name
                // (it called exec) is not: what it used before is counted.
                let newborn = newborn && start_changed;
                let mut tr = if newborn {
                    Tracked::new(&sample.at_birth(), tick_start)
                } else {
                    Tracked::new(sample, now)
                };
                if tr.argv_domains.is_empty() {
                    if let Some(doms) = inherited_domains.clone() {
                        tr.argv_domains = doms;
                    }
                }
                if let Some(dns) = hw.dns {
                    dns.hint_domains(&tr.argv_domains);
                }
                tr.seed_net(
                    net.get(&pid).copied(),
                    has_net_snapshot,
                    hw.net_sockets
                        .map(|smap| smap.get(&pid).map_or(no_sockets, Vec::as_slice)),
                    unbound_of(pid),
                    fast_socks,
                    net_read_at,
                    now,
                );
                if let Some(gmap) = hw.gpu_clients {
                    tr.gpu_time_ns = gmap.get(&pid).map(|(_, ns)| *ns);
                }
                if !newborn {
                    *tracked = tr;
                    tracked_from_now.insert(pid);
                    continue;
                }
                tr.gpu_time_ns = tr.gpu_time_ns.map(|_| 0);
                *tracked = tr;
            }
            if tracked.context.is_empty() && !sample.context.is_empty() {
                tracked.context = sample.context.clone();
            }
            if tracked.argv_domains.is_empty() {
                if !sample.argv_domains.is_empty() {
                    tracked.argv_domains = sample.argv_domains.clone();
                    if let Some(dns) = hw.dns {
                        dns.hint_domains(&tracked.argv_domains);
                    }
                } else if let Some(doms) = inherited_domains {
                    tracked.argv_domains = doms;
                    if let Some(dns) = hw.dns {
                        dns.hint_domains(&tracked.argv_domains);
                    }
                }
            }

            let delta_nj = sample.energy_nj - tracked.energy_nj;
            let raw_dp = sample.penergy_nj.saturating_sub(tracked.penergy_nj);
            let delta_p_nj = raw_dp.min(delta_nj);
            let delta_cpu_ns = sample.cpu_time_ns.saturating_sub(tracked.cpu_time_ns);
            tracked.energy_nj = sample.energy_nj;
            tracked.penergy_nj = sample.penergy_nj;
            tracked.cpu_time_ns = sample.cpu_time_ns;
            tracked.session_cpu_ns += delta_cpu_ns;
            if delta_nj > 0 || delta_cpu_ns > 0 {
                cpu_deltas.push((pid, delta_nj, delta_p_nj, delta_cpu_ns));
            }

            if let Some(gmap) = hw.gpu_clients {
                if let Some(&(_, cur_gns)) = gmap.get(&pid) {
                    if let Some(prev_gns) = tracked.gpu_time_ns {
                        let dg = cur_gns.saturating_sub(prev_gns);
                        if dg > 0 {
                            gpu_deltas.push((pid, dg));
                        }
                    }
                    tracked.gpu_time_ns = Some(cur_gns);
                }
            }

            let cur_intr = sample.interrupt_wkups.max(sample.pkg_idle_wkups);
            let delta_wk = cur_intr.saturating_sub(tracked.interrupt_wkups);
            tracked.interrupt_wkups = cur_intr;
            tracked.session_wakeups += delta_wk;
            tracked.wakeup_window.push(now, tracked.session_wakeups);
            self.session_wakeups += delta_wk;

            let delta_pkg = sample.pkg_idle_wkups.saturating_sub(tracked.pkg_idle_wkups);
            tracked.pkg_idle_wkups = sample.pkg_idle_wkups;
            tracked.session_pkg_wakeups += delta_pkg;
            tracked
                .pkg_wakeup_window
                .push(now, tracked.session_pkg_wakeups);

            tracked.last_seen = now;

            let d_read = sample
                .disk_read_bytes
                .saturating_sub(tracked.disk_read_bytes);
            let d_write = sample
                .disk_write_bytes
                .saturating_sub(tracked.disk_write_bytes);
            tracked.session_disk_read += d_read;
            tracked.session_disk_write += d_write;
            self.session_disk_bytes += d_read + d_write;
            if d_read + d_write > 0 {
                disk_deltas.push((pid, d_read + d_write));
            }

            let cur_disk = (sample.disk_read_bytes, sample.disk_write_bytes);
            let (pr, pw, prev_t) = tracked.disk_prev;
            let elapsed = now.duration_since(prev_t).as_secs_f64();
            if cur_disk != (pr, pw) {
                let dt_s = elapsed.max(0.01);
                tracked.disk_rates = (
                    sample.disk_read_bytes.saturating_sub(pr) as f64 / dt_s,
                    sample.disk_write_bytes.saturating_sub(pw) as f64 / dt_s,
                );
                tracked.disk_prev = (sample.disk_read_bytes, sample.disk_write_bytes, now);
            } else if elapsed > 2.0 {
                tracked.disk_rates = (0.0, 0.0);
            }

            tracked.disk_read_bytes = sample.disk_read_bytes;
            tracked.disk_write_bytes = sample.disk_write_bytes;
            tracked.phys_mem_bytes = sample.phys_mem_bytes;
            tracked.peak_mem_bytes = tracked
                .peak_mem_bytes
                .max(sample.peak_mem_bytes)
                .max(sample.phys_mem_bytes);
            let d_pi = sample.pageins.saturating_sub(tracked.pageins);
            tracked.pageins = sample.pageins;
            tracked.session_pageins += d_pi;
            tracked.mem_window.push(now, sample.phys_mem_bytes);

            let mut proc_net_delta = (0u64, 0u64);
            if let Some(&(rx, tx)) = net.get(&pid) {
                match tracked.net_prev {
                    Some((prx, ptx, pt)) => {
                        let d_rx = rx.saturating_sub(tracked.net_rx_bytes);
                        let d_tx = tx.saturating_sub(tracked.net_tx_bytes);
                        proc_net_delta = (d_rx, d_tx);
                        tracked.session_net_rx += d_rx;
                        tracked.session_net_tx += d_tx;
                        self.session_net_bytes += d_rx + d_tx;

                        if (rx, tx) != (prx, ptx) {
                            // With stamped snapshots the new bytes were
                            // carried between the last two of them. Without
                            // stamps: since the counters last changed.
                            let since_change =
                                net_read_at.saturating_duration_since(pt).as_secs_f64();
                            let dt_s = net_snapshot_dt_s.unwrap_or(since_change).max(0.01);
                            tracked.net_rates = (
                                rx.saturating_sub(prx) as f64 / dt_s,
                                tx.saturating_sub(ptx) as f64 / dt_s,
                            );
                            tracked.net_prev = Some((rx, tx, net_read_at));
                        } else if now.saturating_duration_since(pt).as_secs_f64()
                            > NET_COUNTERS_IDLE_SECS
                        {
                            tracked.net_rates = (0.0, 0.0);
                        }
                    }
                    None => {
                        // First counters of a process tracked since before
                        // the first snapshot: its baseline, not its traffic.
                        tracked.net_prev = Some((rx, tx, net_read_at));
                    }
                }
                tracked.net_rx_bytes = rx;
                tracked.net_tx_bytes = tx;
            } else if let Some((_, _, pt)) = tracked.net_prev {
                if now.saturating_duration_since(pt).as_secs_f64() > NET_COUNTERS_IDLE_SECS {
                    tracked.net_rates = (0.0, 0.0);
                }
            } else if has_net_snapshot {
                // A snapshot without this process: nothing of it is open, so
                // its counters stand at zero and whatever comes is new.
                tracked.net_prev = Some((0, 0, net_read_at));
            }
            if let Some(smap) = hw.net_sockets {
                let socks: &[ProcSocketSample] = smap.get(&pid).map_or(no_sockets, Vec::as_slice);
                if !tracked.net_sockets_seeded {
                    tracked.seed_net_sockets(socks, unbound_of(pid), fast_socks, now);
                } else {
                    tracked.update_net_sockets(
                        socks,
                        unbound_of(pid),
                        fast_socks,
                        proc_net_delta,
                        now,
                        net_fresh,
                        net_snapshot_dt_s,
                        hw.net_stamp.is_some(),
                    );
                }
            } else if !fast_socks.is_empty() {
                tracked.record_fast_sockets(fast_socks);
            }
        }

        // Track non-`scan` GPU clients (`EPERM` UIDs like `WindowServer` pid 408)
        // directly from public `AGXDeviceUserClient` entries so desktop Metal GPU
        // watts are attributed to `WindowServer` instead of disappearing!
        if let Some(gmap) = hw.gpu_clients {
            for (&gpid, (gname, cur_gns)) in gmap {
                if scan.contains_key(&gpid) || gpid <= 0 {
                    continue;
                }
                let fallback_name = if gname.is_empty() {
                    process_name(gpid)
                } else {
                    gname.clone()
                };
                if fallback_name.is_empty() {
                    continue;
                }
                match self.known.entry(gpid) {
                    Entry::Vacant(entry) => {
                        let sample = ProcessSample {
                            name: fallback_name.clone(),
                            ppid: 1,
                            system_pool: fallback_name != "WindowServer",
                            ..Default::default()
                        };
                        let mut tr = Tracked::new(&sample, now);
                        tr.gpu_time_ns = Some(*cur_gns);
                        entry.insert(tr);
                    }
                    Entry::Occupied(mut entry) => {
                        let tr = entry.get_mut();
                        tr.last_seen = now;
                        if let Some(prev_gns) = tr.gpu_time_ns {
                            let dg = cur_gns.saturating_sub(prev_gns);
                            if dg > 0 {
                                gpu_deltas.push((gpid, dg));
                            }
                        }
                        tr.gpu_time_ns = Some(*cur_gns);
                    }
                }
            }
        }

        // 1. Attribute CPU energy: calibrate to measured `hw.soc_cpu_w` when present
        //    (preserving XNU's relative `ri_energy_nj` / `ri_penergy_nj` weights while
        //    including cluster L2/SRAM/CLPC scaling and booking unreadable EPERM CPU
        //    share to `KERNEL_SYNTH_PID`), or use raw `ri_energy_nj` in unit tests.
        //
        // The row is created by the first tick that leaves it something, and
        // its windows begin at the start of that tick, not at `now_ts`: the
        // energy booked right after covers the tick. With a window that
        // began at `now_ts` that energy had no time span, read as 0 W, and
        // was then counted into the next tick's span: twice the row's power
        // one update later, wearing off over the window.
        fn ensure_kernel_entry(
            known: &mut HashMap<i32, Tracked>,
            unread: u32,
            tick_start: Instant,
            now_ts: Instant,
        ) -> &mut Tracked {
            let kname = format!("Kernel & root daemons ({unread} sys procs)");
            let tr = known.entry(KERNEL_SYNTH_PID).or_insert_with(|| {
                let s = ProcessSample {
                    name: kname.clone(),
                    ppid: 1,
                    context: "sudo for per-PID details".into(),
                    ..Default::default()
                };
                Tracked::new(&s, tick_start)
            });
            tr.name = kname;
            tr.last_seen = now_ts;
            tr
        }

        if tick_dt_s > 0.0 && hw.soc_cpu_w > 0.0 {
            let tick_cpu_nj = (hw.soc_cpu_w as f64 * tick_dt_s * 1e9).max(0.0) as u128;
            let sum_raw_e: u128 = cpu_deltas.iter().map(|&(_, e, _, _)| e as u128).sum();
            let sum_cpu_ns: u128 = cpu_deltas.iter().map(|&(_, _, _, ns)| ns as u128).sum();
            let readable_cpu_s = sum_cpu_ns as f64 / 1e9;
            let total_cpu_s = hw.total_busy_cores * tick_dt_s;
            let readable_share = if hw.unreadable_count == 0 {
                1.0
            } else if total_cpu_s > 1e-4 {
                (readable_cpu_s / total_cpu_s).clamp(0.0, 1.0)
            } else if sum_raw_e > 0 {
                1.0
            } else {
                0.0
            };
            let readable_budget_nj = (tick_cpu_nj as f64 * readable_share) as u128;
            let mut distributed_nj = 0u64;
            if readable_budget_nj > 0 && (sum_raw_e > 0 || sum_cpu_ns > 0) {
                for &(pid, raw_e, raw_pe, cns) in &cpu_deltas {
                    let cal_nj = (readable_budget_nj * raw_e as u128)
                        .checked_div(sum_raw_e)
                        .unwrap_or_else(|| (readable_budget_nj * cns as u128) / sum_cpu_ns)
                        as u64;
                    let cal_p_nj = ((cal_nj as u128) * (raw_pe as u128))
                        .checked_div(raw_e as u128)
                        .unwrap_or(0) as u64;
                    let cal_e_nj = cal_nj.saturating_sub(cal_p_nj);
                    if let Some(tr) = self.known.get_mut(&pid) {
                        tr.session_nj += cal_nj;
                        tr.session_p_nj += cal_p_nj;
                        tr.session_e_nj += cal_e_nj;
                        distributed_nj += cal_nj;
                    }
                }
            }
            self.session_nj += distributed_nj;
            let kernel_cpu_nj = (tick_cpu_nj as u64).saturating_sub(distributed_nj);
            if hw.unreadable_count > 0 && kernel_cpu_nj > 0 {
                let ktr =
                    ensure_kernel_entry(&mut self.known, hw.unreadable_count, tick_start, now);
                ktr.session_nj += kernel_cpu_nj;
                ktr.session_e_nj += kernel_cpu_nj;
                self.session_nj += kernel_cpu_nj;
            }
        } else {
            for &(pid, raw_e, raw_pe, _) in &cpu_deltas {
                let raw_ee = raw_e.saturating_sub(raw_pe);
                if let Some(tr) = self.known.get_mut(&pid) {
                    tr.session_nj += raw_e;
                    tr.session_p_nj += raw_pe;
                    tr.session_e_nj += raw_ee;
                    self.session_nj += raw_e;
                }
            }
        }

        // 2. Attribute measured GPU energy across all active Metal clients (including WindowServer).
        if tick_dt_s > 0.0 && hw.soc_gpu_w > 0.0 && !gpu_deltas.is_empty() {
            let sum_gns: u128 = gpu_deltas.iter().map(|(_, g)| *g as u128).sum();
            let tick_gpu_nj = (hw.soc_gpu_w as f64 * tick_dt_s * 1e9).max(0.0) as u128;
            if sum_gns > 0 && tick_gpu_nj > 0 {
                let mut added_total = 0u64;
                for &(pid, dg) in &gpu_deltas {
                    let share_nj = (tick_gpu_nj * dg as u128 / sum_gns) as u64;
                    if let Some(tr) = self.known.get_mut(&pid) {
                        tr.session_gpu_nj += share_nj;
                        added_total += share_nj;
                    }
                }
                self.session_nj += added_total;
            }
        }

        // 3. Attribute measured DRAM energy proportionally to physical RAM footprint
        //    (booking wired/root memory remainder to `KERNEL_SYNTH_PID`).
        //
        //    A process first seen in this update gets no share of this tick,
        //    as it gets none of its CPU, GPU or disk energy: its windows
        //    begin at `now`, and energy booked at that very instant would be
        //    counted into the next tick's span (see `ensure_kernel_entry`).
        //    Its footprint still counts in the denominator, so its share
        //    stays in the remainder.
        if tick_dt_s > 0.0 && hw.soc_dram_w > 0.0 {
            let tick_dram_nj = (hw.soc_dram_w as f64 * tick_dt_s * 1e9).max(0.0) as u128;
            let sum_proc_mem: u128 = self
                .known
                .iter()
                .filter(|(pid, _)| scan.contains_key(pid))
                .map(|(_, tr)| tr.phys_mem_bytes as u128)
                .sum();
            let denom_mem = (hw.mem_used_bytes as u128).max(sum_proc_mem);
            if denom_mem > 0 && tick_dram_nj > 0 {
                let mut added_dram = 0u64;
                for (&pid, tr) in &mut self.known {
                    if scan.contains_key(&pid)
                        && tr.phys_mem_bytes > 0
                        && !tracked_from_now.contains(&pid)
                    {
                        let share_nj =
                            (tick_dram_nj * tr.phys_mem_bytes as u128 / denom_mem) as u64;
                        tr.session_dram_nj += share_nj;
                        added_dram += share_nj;
                    }
                }
                self.session_nj += added_dram;
                let rem_dram_nj = (tick_dram_nj as u64).saturating_sub(added_dram);
                if hw.unreadable_count > 0 && rem_dram_nj > 0 {
                    let rem_mem = hw.mem_used_bytes.saturating_sub(sum_proc_mem as u64);
                    let ktr =
                        ensure_kernel_entry(&mut self.known, hw.unreadable_count, tick_start, now);
                    ktr.phys_mem_bytes = rem_mem;
                    ktr.peak_mem_bytes = ktr.peak_mem_bytes.max(rem_mem);
                    ktr.session_dram_nj += rem_dram_nj;
                    self.session_nj += rem_dram_nj;
                }
            }
        }

        // 4. Attribute measured SSD energy across processes performing disk I/O.
        if tick_dt_s > 0.0 && hw.ssd_w > 0.0 && !disk_deltas.is_empty() {
            let sum_db: u128 = disk_deltas.iter().map(|(_, b)| *b as u128).sum();
            let tick_ssd_nj = (hw.ssd_w as f64 * tick_dt_s * 1e9).max(0.0) as u128;
            if sum_db > 0 && tick_ssd_nj > 0 {
                let mut added_total = 0u64;
                for &(pid, db) in &disk_deltas {
                    let share_nj = (tick_ssd_nj * db as u128 / sum_db) as u64;
                    if let Some(tr) = self.known.get_mut(&pid) {
                        tr.session_ssd_nj += share_nj;
                        added_total += share_nj;
                    }
                }
                self.session_nj += added_total;
            }
        }

        let is_pid_alive = |pid: i32| -> bool {
            scan.contains_key(&pid)
                || (pid == KERNEL_SYNTH_PID && hw.unreadable_count > 0)
                || hw.gpu_clients.is_some_and(|g| g.contains_key(&pid))
        };
        for (&pid, tr) in &mut self.known {
            if is_pid_alive(pid) {
                tr.window.push(now, tr.session_nj);
                tr.p_window.push(now, tr.session_p_nj);
                tr.gpu_window.push(now, tr.session_gpu_nj);
                tr.dram_window.push(now, tr.session_dram_nj);
                tr.ssd_window.push(now, tr.session_ssd_nj);
            }
        }

        self.known
            .retain(|_, tracked| now.duration_since(tracked.last_seen) < KEEP_DEAD_FOR);
        self.window.push(now, self.session_nj);
        self.wakeup_window.push(now, self.session_wakeups);

        let mut total_disk_bps = 0.0f64;
        let mut total_net_bps = 0.0f64;
        let mut total_mem_bytes = 0u64;
        let mut total_mem_delta_bps = 0.0f64;
        for (pid, tr) in &self.known {
            if scan.contains_key(pid) {
                total_disk_bps += tr.disk_rates.0 + tr.disk_rates.1;
                total_net_bps += tr.net_rates.0 + tr.net_rates.1;
                total_mem_bytes = total_mem_bytes.saturating_add(tr.phys_mem_bytes);
                total_mem_delta_bps += tr.mem_window.signed_rate_per_sec();
            }
        }

        let mut top: Vec<(i32, &Tracked)> = self
            .known
            .iter()
            .filter(|(_, tracked)| tracked.total_session_nj() > 0)
            .map(|(&pid, tracked)| (pid, tracked))
            .collect();
        top.sort_unstable_by(|a, b| {
            b.1.total_session_nj()
                .cmp(&a.1.total_session_nj())
                .then(a.0.cmp(&b.0))
        });

        top.truncate(MAX_REPORTED);

        let bundle_roots = build_bundle_roots(&self.known, scan);
        let root_map: HashMap<i32, (i32, String)> = self
            .known
            .keys()
            .map(|&pid| (pid, resolve_tree_root(pid, &self.known, &bundle_roots)))
            .collect();

        // Correlate multi-window IPC slot IDs (`[<slot>-...]` / `[<slot>:...]`) within
        // each owning root so generic slot helpers (e.g. `fileWatcher [3:...]`) inherit
        // the named window/workspace scope (`[3-2]` -> `homy · fileWatcher`).
        let mut slot_scopes: HashMap<(i32, u32), String> = HashMap::new();
        for (&pid, tr) in &self.known {
            if let Some(slot) = tr.ipc_slot {
                let primary = tr.context.split(" · ").next().unwrap_or(&tr.context).trim();
                if !primary.is_empty() && !is_generic_ipc_role(primary) {
                    if let Some(&(rpid, _)) = root_map.get(&pid) {
                        slot_scopes
                            .entry((rpid, slot))
                            .or_insert_with(|| primary.to_string());
                    }
                }
            }
        }
        let enrich_pp = |mut pp: ProcessPower, tr: &Tracked| -> ProcessPower {
            if let Some(slot) = tr.ipc_slot {
                if is_generic_ipc_role(pp.context.trim()) {
                    if let Some(scope) = slot_scopes.get(&(pp.group_root_pid, slot)) {
                        pp.context = if pp.context.is_empty() {
                            scope.clone()
                        } else {
                            format!("{scope} · {}", pp.context)
                        };
                    }
                }
            }
            pp
        };

        let endpoints = (!hw.skip_net_endpoints).then_some(hw.dns);
        let processes: Vec<ProcessPower> = top
            .into_iter()
            .map(|(pid, tracked)| {
                let root = root_map
                    .get(&pid)
                    .cloned()
                    .unwrap_or_else(|| resolve_tree_root(pid, &self.known, &bundle_roots));
                let wctx = hw.windows.and_then(|w| w.get(&pid));
                enrich_pp(
                    tracked.to_process_power(pid, is_pid_alive(pid), root, wctx, endpoints),
                    tracked,
                )
            })
            .collect();

        // Include ALL tracked processes in `candidates` so the TUI never drops
        // any app or helper child across Power / Memory / Disk / Net / Wakeups.
        let mut candidates: Vec<ProcessPower> = self
            .known
            .iter()
            .map(|(&pid, tr)| {
                let root = root_map
                    .get(&pid)
                    .cloned()
                    .unwrap_or_else(|| resolve_tree_root(pid, &self.known, &bundle_roots));
                let wctx = hw.windows.and_then(|w| w.get(&pid));
                enrich_pp(
                    tr.to_process_power(pid, is_pid_alive(pid), root, wctx, endpoints),
                    tr,
                )
            })
            .collect();
        candidates
            .sort_unstable_by(|a, b| b.energy_mj.total_cmp(&a.energy_mj).then(a.pid.cmp(&b.pid)));

        ProcessReport {
            processes,
            candidates,
            total_power_w: self.window.power_w(),
            total_energy_mj: self.session_nj as f64 / 1e6,
            total_disk_bps,
            total_disk_bytes: self.session_disk_bytes,
            total_net_bps,
            total_net_bytes: self.session_net_bytes,
            total_wakeups_per_sec: self.wakeup_window.rate_per_sec(),
            total_wakeups: self.session_wakeups,
            total_mem_bytes,
            total_mem_delta_bps,
        }
    }
}

// ── Network counters ─────────────────────────────────────────────────────────

/// Per-process network counters cost a `nettop` subprocess per reading, far
/// more than the rest of a scan, so they are refreshed only this often and the
/// last reading is reused in between.
pub const NET_COUNTERS_REFRESH: Duration = Duration::from_secs(2);

/// How long the network counters of a process must stay unchanged before a
/// consumer may call it idle. Derived from the refresh period because a shorter
/// wait mistakes the pause before the next refresh for silence; the margin
/// covers a consumer that itself polls only every 2 s.
pub const NET_COUNTERS_IDLE_SECS: f64 = 2.5 * NET_COUNTERS_REFRESH.as_secs_f64();

/// Whether something last refreshed at `last` (`None`: never) is due at `now`.
pub fn refresh_due(last: Option<Instant>, now: Instant, period: Duration) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= period)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    // Expected numbers come from compiling <sys/resource.h> (macOS 27 SDK)
    // with the C compiler: sizeof and offsetof of struct rusage_info_v6.
    #[test]
    fn rusage_info_v6_matches_the_c_layout() {
        assert_eq!(size_of::<RusageInfoV6>(), 464);
        assert_eq!(align_of::<RusageInfoV6>(), 8);
        assert_eq!(offset_of!(RusageInfoV6, ri_phys_footprint), 72);
        assert_eq!(offset_of!(RusageInfoV6, ri_diskio_bytesread), 144);
        assert_eq!(offset_of!(RusageInfoV6, ri_diskio_byteswritten), 152);
        assert_eq!(offset_of!(RusageInfoV6, ri_billed_energy), 264);
        // rusage_info_v4 ends where ri_flags begins.
        assert_eq!(offset_of!(RusageInfoV6, ri_flags), 296);
        assert_eq!(offset_of!(RusageInfoV6, ri_energy_nj), 336);
        assert_eq!(offset_of!(RusageInfoV6, ri_reserved), 416);
    }

    #[test]
    fn energy_comes_from_the_field_the_flavor_provides() {
        let info = RusageInfoV6 {
            ri_billed_energy: 3,
            ri_energy_nj: 7,
            ..Default::default()
        };
        assert_eq!(info.energy_nj(RUSAGE_INFO_V6), 7);
        assert_eq!(info.energy_nj(RUSAGE_INFO_V4), 3);
    }

    #[test]
    fn rejected_flavor_reads_as_none() {
        // rusage_flavor() relies on this to detect a kernel without V6. A
        // negative flavor can never become valid, so nothing is written.
        assert!(read_rusage(std::process::id() as i32, -1).is_none());
    }

    #[test]
    fn scan_includes_this_process() {
        let scan = read_all_process_energy();
        let own = scan
            .get(&(std::process::id() as i32))
            .expect("our own process must be readable");
        assert!(!own.name.is_empty());
        assert!(own.phys_mem_bytes > 0);
    }

    // ── ProcessTracker ───────────────────────────────────────────────────

    /// Nanojoules per joule.
    const J: u64 = 1_000_000_000;

    fn scan(processes: &[(i32, &str, u64)]) -> ProcessScan {
        processes
            .iter()
            .map(|&(pid, name, energy_nj)| {
                let sample = ProcessSample {
                    name: name.to_string(),
                    energy_nj,
                    ..Default::default()
                };
                (pid, sample)
            })
            .collect()
    }

    fn row(report: &ProcessReport, pid: i32) -> Option<&ProcessPower> {
        report.processes.iter().find(|p| p.pid == pid)
    }

    /// A clock for the tests: `at(3.0)` is three seconds after its start.
    fn clock() -> impl Fn(f64) -> Instant {
        let start = Instant::now();
        move |secs| start + Duration::from_secs_f64(secs)
    }

    #[test]
    fn first_sight_only_sets_the_baseline() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        // 50 J were used before we started watching; none of it is ours.
        let report = tracker.update(&scan(&[(1, "old-timer", 50 * J)]), at(0.0));
        assert!(report.processes.is_empty());
        assert_eq!(report.total_energy_mj, 0.0);
        assert_eq!(report.total_power_w, 0.0);
    }

    #[test]
    fn steady_process_reports_power_and_session_energy() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(1, "busy", 50 * J)]), at(0.0));

        let report = tracker.update(&scan(&[(1, "busy", 52 * J)]), at(1.0));
        let busy = row(&report, 1).expect("listed once it has used energy");
        assert_eq!(busy.name, "busy");
        assert!(busy.alive);
        assert_eq!(busy.power_w, 2.0);
        assert_eq!(busy.energy_mj, 2000.0);
        assert_eq!(report.total_power_w, 2.0);
        assert_eq!(report.total_energy_mj, 2000.0);

        // 3 J over the 2 s seen so far.
        let report = tracker.update(&scan(&[(1, "busy", 53 * J)]), at(2.0));
        assert_eq!(row(&report, 1).unwrap().power_w, 1.5);
        assert_eq!(row(&report, 1).unwrap().energy_mj, 3000.0);
    }

    #[test]
    fn power_covers_one_window_and_no_more() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        // 1 W for ten seconds, then 3 W.
        let energy_at = |sec: u64| {
            if sec <= 10 {
                sec * J
            } else {
                10 * J + (sec - 10) * 3 * J
            }
        };
        let mut power_at = Vec::new();
        for sec in 0..=20 {
            let report = tracker.update(&scan(&[(1, "p", energy_at(sec))]), at(sec as f64));
            power_at.push(report.total_power_w);
            assert_eq!(
                row(&report, 1).map_or(0.0, |p| p.power_w),
                report.total_power_w,
                "a lone process is the whole total"
            );
        }
        assert_eq!(power_at[10], 1.0);
        // Two of the last five seconds at 3 W: (3 * 1 + 2 * 3) / 5.
        assert!((power_at[12] - 1.8).abs() < 1e-6, "got {}", power_at[12]);
        // One window after the step the old level is gone. Averaging the
        // total a second time would still be on its way up here.
        assert_eq!(power_at[15], 3.0);
        assert_eq!(power_at[20], 3.0);
    }

    #[test]
    fn renamed_pid_is_a_new_process() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(7, "old", 10 * J)]), at(0.0));
        tracker.update(&scan(&[(7, "old", 12 * J)]), at(1.0));

        // The pid comes back under another name with an unrelated counter.
        let report = tracker.update(&scan(&[(7, "new", 40 * J)]), at(2.0));
        assert!(
            row(&report, 7).is_none(),
            "the newcomer has used nothing yet"
        );
        assert_eq!(
            report.total_energy_mj, 2000.0,
            "what `old` used stays counted"
        );

        let report = tracker.update(&scan(&[(7, "new", 41 * J)]), at(3.0));
        let new = row(&report, 7).unwrap();
        assert_eq!(new.name, "new");
        assert_eq!(new.energy_mj, 1000.0);
        assert_eq!(new.power_w, 1.0);
        assert_eq!(report.total_energy_mj, 3000.0);
    }

    #[test]
    fn counter_going_backwards_is_a_new_process() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(7, "p", 10 * J)]), at(0.0));
        tracker.update(&scan(&[(7, "p", 12 * J)]), at(1.0));

        let report = tracker.update(&scan(&[(7, "p", J)]), at(2.0));
        assert!(row(&report, 7).is_none());
        assert_eq!(report.total_energy_mj, 2000.0);

        let report = tracker.update(&scan(&[(7, "p", J + J / 2)]), at(3.0));
        assert_eq!(row(&report, 7).unwrap().energy_mj, 500.0);
        assert_eq!(report.total_energy_mj, 2500.0);
    }

    #[test]
    fn dead_process_draws_nothing_but_keeps_its_energy() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(1, "dies", 10 * J), (2, "lives", 20 * J)]), at(0.0));
        tracker.update(&scan(&[(1, "dies", 12 * J), (2, "lives", 21 * J)]), at(1.0));

        // Gone from the very next scan: zero power at once, not a repeat of
        // the 2 W it drew while it lived.
        let report = tracker.update(&scan(&[(2, "lives", 22 * J)]), at(2.0));
        let dead = row(&report, 1).expect("stays listed for a while");
        assert!(!dead.alive);
        assert_eq!(dead.power_w, 0.0);
        assert_eq!(dead.energy_mj, 2000.0);
        assert_eq!(row(&report, 2).unwrap().power_w, 1.0);
        assert_eq!(report.total_energy_mj, 4000.0);

        // Once the energy it really used has left the window, the total is
        // the survivor's power alone.
        let mut report = report;
        for sec in 3..=8 {
            report = tracker.update(&scan(&[(2, "lives", (20 + sec) * J)]), at(sec as f64));
            assert_eq!(row(&report, 1).unwrap().power_w, 0.0);
            assert_eq!(row(&report, 1).unwrap().energy_mj, 2000.0);
        }
        assert_eq!(report.total_power_w, 1.0);
    }

    #[test]
    fn total_catches_up_with_a_new_process_within_one_window() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        // An idle process for ten seconds, then one drawing 2 W appears.
        for sec in 0..10 {
            tracker.update(&scan(&[(1, "idle", J)]), at(sec as f64));
        }
        let report = tracker.update(&scan(&[(1, "idle", J), (2, "new", 0)]), at(10.0));
        assert!(row(&report, 2).is_none(), "first sight sets the baseline");

        let report = tracker.update(&scan(&[(1, "idle", J), (2, "new", 2 * J)]), at(11.0));
        // The row is its true rate; the total spreads 2 J over the 5 s window.
        assert_eq!(row(&report, 2).unwrap().power_w, 2.0);
        assert_eq!(report.total_power_w, 0.4);

        let report = tracker.update(&scan(&[(1, "idle", J), (2, "new", 10 * J)]), at(15.0));
        assert_eq!(row(&report, 2).unwrap().power_w, 2.0);
        assert_eq!(report.total_power_w, 2.0);
    }

    #[test]
    fn forgetting_a_dead_process_does_not_lower_the_total() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(1, "dies", 10 * J), (2, "lives", 20 * J)]), at(0.0));
        tracker.update(&scan(&[(1, "dies", 15 * J), (2, "lives", 20 * J)]), at(1.0));

        let mut previous_total = 0.0;
        let mut listed_at = Vec::new();
        for sec in 2..=40 {
            let report = tracker.update(&scan(&[(2, "lives", 20 * J)]), at(sec as f64));
            assert!(report.total_energy_mj >= previous_total);
            previous_total = report.total_energy_mj;
            listed_at.push((sec, row(&report, 1).is_some()));
        }
        assert_eq!(previous_total, 5000.0);
        // Last seen at 1 s, so listed until 30 s later and not beyond.
        assert!(listed_at.contains(&(30, true)));
        assert!(listed_at.contains(&(31, false)));
    }

    #[test]
    fn process_missing_from_one_scan_resumes_without_losing_energy() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(1, "p", 10 * J)]), at(0.0));
        tracker.update(&scan(&[(1, "p", 11 * J)]), at(1.0));
        let report = tracker.update(&scan(&[]), at(2.0));
        assert!(!row(&report, 1).unwrap().alive);

        let report = tracker.update(&scan(&[(1, "p", 13 * J)]), at(3.0));
        let back = row(&report, 1).unwrap();
        assert!(back.alive);
        assert_eq!(back.energy_mj, 3000.0);
        assert_eq!(back.power_w, 1.0);
    }

    #[test]
    fn empty_scan_reports_positive_zero() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        for sec in 0..3 {
            let report = tracker.update(&ProcessScan::new(), at(sec as f64));
            assert!(report.processes.is_empty());
            // Bit patterns, because -0.0 == 0.0 but prints as "-0.0".
            assert_eq!(report.total_power_w.to_bits(), 0.0f32.to_bits());
            assert_eq!(report.total_energy_mj.to_bits(), 0.0f64.to_bits());
        }
    }

    #[test]
    fn reports_the_top_processes_by_session_energy() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let pids = 1..=(MAX_REPORTED as i32 + 10);
        let before: Vec<_> = pids.clone().map(|pid| (pid, "p", 0)).collect();
        // Higher pids use more; pids 1 and 2 tie.
        let after: Vec<_> = pids
            .clone()
            .map(|pid| (pid, "p", pid.max(2) as u64 * J))
            .collect();
        tracker.update(&scan(&before), at(0.0));
        let report = tracker.update(&scan(&after), at(1.0));

        assert_eq!(report.processes.len(), MAX_REPORTED);
        let listed: Vec<i32> = report.processes.iter().map(|p| p.pid).collect();
        let expected: Vec<i32> = pids.clone().rev().take(MAX_REPORTED).collect();
        assert_eq!(listed, expected);
        // The total covers every process, listed or not.
        let all_joules: u64 = pids.map(|pid| pid.max(2) as u64).sum();
        assert_eq!(report.total_energy_mj, all_joules as f64 * 1000.0);
    }

    #[test]
    fn refresh_is_due_at_first_and_then_once_per_period() {
        let at = clock();
        let period = Duration::from_secs(2);
        assert!(refresh_due(None, at(0.0), period));
        assert!(!refresh_due(Some(at(0.0)), at(0.25), period));
        assert!(!refresh_due(Some(at(0.0)), at(1.99), period));
        assert!(refresh_due(Some(at(0.0)), at(2.0), period));

        // The sampler's loop at its default 250 ms tick, for 12 s.
        let mut last = None;
        let mut refreshes = 0;
        for tick in 0..48 {
            let now = at(tick as f64 * 0.25);
            if refresh_due(last, now, period) {
                last = Some(now);
                refreshes += 1;
            }
        }
        assert_eq!(refreshes, 6, "not once per tick (48)");
    }

    #[test]
    fn equal_energies_are_listed_in_pid_order() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        tracker.update(&scan(&[(9, "a", 0), (3, "b", 0), (5, "c", 0)]), at(0.0));
        let report = tracker.update(&scan(&[(9, "a", J), (3, "b", J), (5, "c", J)]), at(1.0));
        let listed: Vec<i32> = report.processes.iter().map(|p| p.pid).collect();
        assert_eq!(listed, [3, 5, 9]);
    }

    #[test]
    fn system_worker_pools_fold_while_user_binaries_stay_separate() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let make = |e: u64| {
            let mut s = ProcessScan::new();
            for (imp_pid, pdf_pid) in [(1704, 1706), (1705, 1707), (1824, 1825)] {
                s.insert(
                    imp_pid,
                    ProcessSample {
                        name: "LegacyImporterHost".to_string(),
                        ppid: 1,
                        system_pool: true,
                        energy_nj: e,
                        phys_mem_bytes: 16 * 1024,
                        ..Default::default()
                    },
                );
                // CGPDFService XPC whose responsibility PID points to a specific
                // LegacyImporterHost worker (`ppid = imp_pid`) must fold into the
                // same system pool rather than being orphaned under `+imp_pid`!
                s.insert(
                    pdf_pid,
                    ProcessSample {
                        name: "CGPDFService".to_string(),
                        ppid: imp_pid,
                        system_pool: true,
                        energy_nj: e,
                        phys_mem_bytes: 224 * 1024,
                        ..Default::default()
                    },
                );
            }
            for pid in [801, 802] {
                s.insert(
                    pid,
                    ProcessSample {
                        name: "macpow".to_string(),
                        ppid: 1,
                        system_pool: false,
                        energy_nj: e,
                        phys_mem_bytes: 2 * 1024 * 1024,
                        ..Default::default()
                    },
                );
            }
            s
        };
        tracker.update(&make(0), at(0.0));
        let rep = tracker.update(&make(J), at(1.0));

        let imp_roots: Vec<i32> = rep
            .candidates
            .iter()
            .filter(|p| p.name == "LegacyImporterHost" || p.name == "CGPDFService")
            .map(|p| p.group_root_pid)
            .collect();
        assert_eq!(imp_roots.len(), 6);
        assert!(imp_roots[0] < -10_000, "expected synthetic system pool id");
        assert!(
            imp_roots.iter().all(|&r| r == imp_roots[0]),
            "both LegacyImporterHost and its CGPDFService children must share one pool id"
        );

        let user_roots: Vec<i32> = rep
            .candidates
            .iter()
            .filter(|p| p.name == "macpow")
            .map(|p| p.group_root_pid)
            .collect();
        assert_eq!(user_roots, vec![801, 802]);
    }

    #[test]
    fn outer_bundles_shells_cursor_agents_and_full_names_group_cleanly() {
        // 1. Name refinement & cursor-agent workspace context
        assert_eq!(
            refine_process_name(
                "com.apple.quicklook.ThumbnailsA",
                "/System/Library/Frameworks/QuickLookThumbnailing.framework/Support/com.apple.quicklook.ThumbnailsAgent",
                &[]
            ),
            "com.apple.quicklook.ThumbnailsAgent"
        );
        let ca_args = vec![
            "/Users/me/Library/Application Support/Cursor/agent-cli/.local/bin/cursor-agent"
                .to_string(),
            "--worker-dir".to_string(),
            "/Users/me/Projects/swap".to_string(),
        ];
        assert_eq!(
            refine_process_name("node", "/Users/me/.local/share/cursor-agent/node", &ca_args),
            "cursor-agent"
        );
        assert_eq!(parse_procargs_context("cursor-agent", &ca_args), "swap");

        // 2. System pool paths include Cryptexes/iOSSupport/Developer, exclude Safari.app
        assert!(is_system_pool_path(
            "/System/Volumes/Preboot/Cryptexes/App/usr/libexec/webpushd"
        ));
        assert!(is_system_pool_path(
            "/System/iOSSupport/System/Library/ExtensionKit/Extensions/SiriAUSP.appex/Contents/MacOS/SiriAUSP"
        ));
        assert!(is_system_pool_path(
            "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/XPCServices/Sim.xpc"
        ));
        assert!(!is_system_pool_path(
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari"
        ));

        // 3. Bundle unification + shell folding + independent CLI commands
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let make = |e: u64| {
            let mut s = ProcessScan::new();
            // Slack + ShipIt in same outer .app bundle
            s.insert(
                712,
                ProcessSample {
                    name: "Slack".into(),
                    ppid: 1,
                    outer_bundle: extract_outer_app_bundle(
                        "/Applications/Slack.app/Contents/MacOS/Slack",
                    ),
                    energy_nj: e,
                    ..Default::default()
                },
            );
            s.insert(
                9877,
                ProcessSample {
                    name: "ShipIt".into(),
                    ppid: 1,
                    outer_bundle: extract_outer_app_bundle(
                        "/Applications/Slack.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt",
                    ),
                    energy_nj: e,
                    ..Default::default()
                },
            );
            // Terminal (pid 748) -> unreadable login (pid 2845, not in scan) -> -zsh (pid 3014, rpid=748) -> macpow #1 (pid 6001)
            s.insert(
                748,
                ProcessSample {
                    name: "Terminal".into(),
                    ppid: 1,
                    outer_bundle: extract_outer_app_bundle(
                        "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
                    ),
                    energy_nj: e,
                    ..Default::default()
                },
            );
            s.insert(
                3014,
                ProcessSample {
                    name: "-zsh".into(),
                    ppid: 2845,
                    rpid: 748,
                    energy_nj: e,
                    ..Default::default()
                },
            );
            s.insert(
                6001,
                ProcessSample {
                    name: "macpow".into(),
                    ppid: 3014,
                    energy_nj: e,
                    ..Default::default()
                },
            );
            // Cursor (pid 51864) -> zsh (pid 52752) -> macpow #2 (pid 6002)
            s.insert(
                51864,
                ProcessSample {
                    name: "Cursor".into(),
                    ppid: 1,
                    outer_bundle: extract_outer_app_bundle(
                        "/Applications/Cursor.app/Contents/MacOS/Cursor",
                    ),
                    energy_nj: e,
                    ..Default::default()
                },
            );
            s.insert(
                52752,
                ProcessSample {
                    name: "zsh".into(),
                    ppid: 51864,
                    rpid: 51864,
                    energy_nj: e,
                    ..Default::default()
                },
            );
            s.insert(
                6002,
                ProcessSample {
                    name: "macpow".into(),
                    ppid: 52752,
                    energy_nj: e,
                    ..Default::default()
                },
            );
            // Two detached cursor-agent workers fold together
            for (pid, ws) in [(85400, "swap"), (85569, "sonr")] {
                s.insert(
                    pid,
                    ProcessSample {
                        name: "cursor-agent".into(),
                        ppid: 1,
                        context: ws.into(),
                        energy_nj: e,
                        ..Default::default()
                    },
                );
            }
            s
        };
        tracker.update(&make(0), at(0.0));
        let rep = tracker.update(&make(J), at(1.0));
        let root_of = |pid: i32| -> (i32, String) {
            let p = rep.candidates.iter().find(|p| p.pid == pid).unwrap();
            (p.group_root_pid, p.group_root_name.clone())
        };

        assert_eq!(
            root_of(9877),
            (712, "Slack".into()),
            "ShipIt folds into Slack.app"
        );
        assert_eq!(
            root_of(3014),
            (748, "Terminal".into()),
            "-zsh folds past unreadable login into Terminal"
        );
        assert_eq!(
            root_of(52752),
            (51864, "Cursor".into()),
            "integrated zsh folds into Cursor"
        );
        assert_eq!(
            root_of(6001),
            (6001, "macpow".into()),
            "CLI job 1 stays independent"
        );
        assert_eq!(
            root_of(6002),
            (6002, "macpow".into()),
            "CLI job 2 stays independent"
        );
        assert_eq!(
            root_of(85400),
            root_of(85569),
            "detached cursor-agent workers fold into one pool"
        );
    }

    #[test]
    fn tracker_attributes_endpoint_rates_session_deltas_closed_sockets_and_idle_decay() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let aws1: IpAddr = "52.21.130.202".parse().unwrap();
        let aws2: IpAddr = "3.92.129.183".parse().unwrap();
        let cf: IpAddr = "104.18.18.125".parse().unwrap();
        let unrec: IpAddr = "198.51.100.42".parse().unwrap();

        let dns = DnsResolver::with_entries([
            (
                aws1,
                Some("ec2-52-21-130-202.compute-1.amazonaws.com".into()),
            ),
            (
                aws2,
                Some("ec2-3-92-129-183.compute-1.amazonaws.com".into()),
            ),
            (unrec, None),
        ]);

        let sock = |lport: u16, ip: IpAddr, rport: u16, rx: u64, tx: u64| ProcSocketSample {
            proto: 1,
            local_port: lport,
            remote_ip: ip,
            remote_port: rport,
            scope_iface: String::new(),
            rx_bytes: rx,
            tx_bytes: tx,
        };

        // Tick 0 (t=0s): pre-existing socket traffic sets the session baseline to 0.
        let net0 = HashMap::from([(42, (100_000u64, 50_000u64))]);
        let socks0 = HashMap::from([(42, vec![sock(50001, aws1, 443, 100_000, 50_000)])]);
        let rep0 = tracker.update_full(
            &scan(&[(42, "worker", 10 * J)]),
            &net0,
            ProcessHwContext {
                net_sockets: Some(&socks0),
                dns: Some(&dns),
                ..Default::default()
            },
            at(0.0),
        );
        let p0 = rep0.candidates.iter().find(|p| p.pid == 42).unwrap();
        assert_eq!(p0.session_net_rx_bytes, 0);
        assert!(
            p0.net_endpoints.is_empty(),
            "pre-session baseline must not report session endpoint bytes"
        );

        // Tick 1 (t=2s): socket 50001 grows (+20 KB rx, +4 KB tx), second EC2 socket 50002
        // opens (+10 KB rx, +2 KB tx), Cloudflare socket 50003 (+6 KB rx, +2 KB tx),
        // unrecognized raw IP 198.51.100.42 (+4 KB rx, +1 KB tx), PLUS unattributed UDP/ephemeral
        // remainder (+6 KB rx, +1 KB tx in `net1` beyond all open sockets)!
        let net1 = HashMap::from([(42, (146_000u64, 60_000u64))]);
        let socks1 = HashMap::from([(
            42,
            vec![
                sock(50001, aws1, 443, 120_000, 54_000),
                sock(50002, aws2, 443, 10_000, 2_000),
                sock(50003, cf, 443, 6_000, 2_000),
                sock(50004, unrec, 8443, 4_000, 1_000),
            ],
        )]);
        let rep1 = tracker.update_full(
            &scan(&[(42, "worker", 12 * J)]),
            &net1,
            ProcessHwContext {
                net_sockets: Some(&socks1),
                dns: Some(&dns),
                ..Default::default()
            },
            at(2.0),
        );
        let p1 = rep1.candidates.iter().find(|p| p.pid == 42).unwrap();
        assert_eq!(p1.net_endpoints.len(), 3);
        // Named hosts come first (`amazonaws.com`, `cloudflare.com`), `Other Hosts` sits last!
        assert_eq!(p1.net_endpoints[0].host, "amazonaws.com");
        assert_eq!(p1.net_endpoints[0].session_rx_bytes, 30_000);
        assert_eq!(p1.net_endpoints[0].session_tx_bytes, 6_000);
        assert_eq!(p1.net_endpoints[0].rx_bps, 15_000.0);
        assert_eq!(p1.net_endpoints[0].tx_bps, 3_000.0);

        assert_eq!(p1.net_endpoints[1].host, "cloudflare.com");
        assert_eq!(p1.net_endpoints[1].session_rx_bytes, 6_000);
        assert_eq!(p1.net_endpoints[1].session_tx_bytes, 2_000);
        assert_eq!(p1.net_endpoints[1].rx_bps, 3_000.0);
        assert_eq!(p1.net_endpoints[1].tx_bps, 1_000.0);

        // Unrecognized IP (4_000 rx, 1_000 tx) + unattributed remainder (6_000 rx, 1_000 tx)
        // merge into `Other Hosts` (10_000 rx, 2_000 tx -> 5_000 B/s rx, 1_000 B/s tx)!
        assert_eq!(p1.net_endpoints[2].host, OTHER_HOSTS_LABEL);
        assert_eq!(p1.net_endpoints[2].session_rx_bytes, 10_000);
        assert_eq!(p1.net_endpoints[2].session_tx_bytes, 2_000);
        assert_eq!(p1.net_endpoints[2].rx_bps, 5_000.0);
        assert_eq!(p1.net_endpoints[2].tx_bps, 1_000.0);
        assert_eq!(
            p1.net_endpoints
                .iter()
                .map(|e| e.session_rx_bytes)
                .sum::<u64>(),
            p1.session_net_rx_bytes
        );
        assert_eq!(
            p1.net_endpoints
                .iter()
                .map(|e| e.session_tx_bytes)
                .sum::<u64>(),
            p1.session_net_tx_bytes
        );

        // Tick 2 (t=4s): socket 50001 closes and vanishes, while a new ephemeral socket 50009
        // to aws1 transfers +8_000 rx -> cumulative session total must rise to 38_000 rx!
        let net2 = HashMap::from([(42, (154_000u64, 60_000u64))]);
        let socks2 = HashMap::from([(
            42,
            vec![
                sock(50002, aws2, 443, 10_000, 2_000),
                sock(50003, cf, 443, 6_000, 2_000),
                sock(50004, unrec, 8443, 4_000, 1_000),
                sock(50009, aws1, 443, 8_000, 0),
            ],
        )]);
        let rep2 = tracker.update_full(
            &scan(&[(42, "worker", 14 * J)]),
            &net2,
            ProcessHwContext {
                net_sockets: Some(&socks2),
                dns: Some(&dns),
                ..Default::default()
            },
            at(4.0),
        );
        let p2 = rep2.candidates.iter().find(|p| p.pid == 42).unwrap();
        let aws_ep = p2
            .net_endpoints
            .iter()
            .find(|e| e.host == "amazonaws.com")
            .unwrap();
        assert_eq!(aws_ep.session_rx_bytes, 38_000);
        assert_eq!(aws_ep.session_tx_bytes, 6_000);
        assert_eq!(aws_ep.rx_bps, 4_000.0); // +8_000 rx over 2.0s

        // Tick 3 (t=10s, > NET_COUNTERS_IDLE_SECS with unchanged counters): rates decay to 0, totals stay!
        let rep3 = tracker.update_full(
            &scan(&[(42, "worker", 15 * J)]),
            &net2,
            ProcessHwContext {
                net_sockets: Some(&socks2),
                dns: Some(&dns),
                ..Default::default()
            },
            at(10.0),
        );
        let p3 = rep3.candidates.iter().find(|p| p.pid == 42).unwrap();
        let aws_idle = p3
            .net_endpoints
            .iter()
            .find(|e| e.host == "amazonaws.com")
            .unwrap();
        assert_eq!(aws_idle.rx_bps, 0.0);
        assert_eq!(aws_idle.tx_bps, 0.0);
        assert_eq!(aws_idle.session_rx_bytes, 38_000);

        // Tick 4 (t=12s): process exits -> alive=false, rates=0, endpoint session totals kept!
        let rep4 = tracker.update_full(
            &ProcessScan::new(),
            &net2,
            ProcessHwContext {
                net_sockets: Some(&socks2),
                dns: Some(&dns),
                ..Default::default()
            },
            at(12.0),
        );
        let p4 = rep4.candidates.iter().find(|p| p.pid == 42).unwrap();
        assert!(!p4.alive);
        assert_eq!(p4.net_endpoints[0].session_rx_bytes, 38_000);
        assert_eq!(p4.net_endpoints[0].rx_bps, 0.0);
    }

    #[test]
    fn short_lived_fast_sockets_and_argv_domains_rescue_closed_socket_traffic() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let aws_ip: IpAddr = "52.21.130.202".parse().unwrap();
        let lo_ip: IpAddr = "127.0.0.1".parse().unwrap();

        let dns = DnsResolver::with_entries_and_hints(
            [(
                aws_ip,
                Some("ec2-52-21-130-202.compute-1.amazonaws.com".into()),
            )],
            [],
            [(
                "api2.cursor.sh".into(),
                "api2.cursor.sh".into(),
                vec![aws_ip],
            )],
        );

        let make_scan = |e_nj: u64| -> ProcessScan {
            HashMap::from([(
                77,
                ProcessSample {
                    name: "cursor-agent".into(),
                    argv_domains: vec!["api2.cursor.sh".into()],
                    energy_nj: e_nj,
                    cpu_time_ns: e_nj,
                    ..Default::default()
                },
            )])
        };

        // t=0.0s: initial `nettop` baseline (0 bytes, no active sockets yet)
        let net0 = HashMap::from([(77, (1_000u64, 500u64))]);
        let empty_socks: HashMap<i32, Vec<ProcSocketSample>> = HashMap::new();
        tracker.update_full(
            &make_scan(J),
            &net0,
            ProcessHwContext {
                net_sockets: Some(&empty_socks),
                net_stamp: Some(at(0.0)),
                dns: Some(&dns),
                ..Default::default()
            },
            at(0.0),
        );

        // t=0.5s: 250ms XNU fast socket scan catches a short-lived HTTPS connection to
        // `52.21.130.202:443` alongside a persistent `127.0.0.1:54321` IPC socket,
        // while `net_stamp` is still `at(0.0)` (`nettop` hasn't run yet).
        let fast1 = HashMap::from([(
            77,
            vec![
                FastSocketTuple {
                    proto: 1,
                    local_port: 61001,
                    remote_ip: lo_ip,
                    remote_port: 54321,
                    scope_iface: String::new(),
                },
                FastSocketTuple {
                    proto: 1,
                    local_port: 61002,
                    remote_ip: aws_ip,
                    remote_port: 443,
                    scope_iface: String::new(),
                },
            ],
        )]);
        tracker.update_full(
            &make_scan(2 * J),
            &net0,
            ProcessHwContext {
                net_sockets: Some(&empty_socks),
                fast_sockets: Some(&fast1),
                net_stamp: Some(at(0.0)),
                dns: Some(&dns),
                ..Default::default()
            },
            at(0.5),
        );

        // t=2.0s: socket `61002` already closed before `nettop` ran (`empty_socks`),
        // but `nettop`'s cumulative process total rose by +50_000 rx / +4_000 tx!
        let net2 = HashMap::from([(77, (51_000u64, 4_500u64))]);
        let rep2 = tracker.update_full(
            &make_scan(3 * J),
            &net2,
            ProcessHwContext {
                net_sockets: Some(&empty_socks),
                net_stamp: Some(at(2.0)),
                dns: Some(&dns),
                ..Default::default()
            },
            at(2.0),
        );

        let p = rep2.candidates.iter().find(|p| p.pid == 77).unwrap();
        // 100% of closed-socket bytes are rescued to `api2.cursor.sh` (from `argv`),
        // NOT generic `amazonaws.com`, NOT `localhost`, and NOT `Other Hosts`!
        assert_eq!(p.net_endpoints.len(), 1);
        assert_eq!(p.net_endpoints[0].host, "api2.cursor.sh");
        assert_eq!(p.net_endpoints[0].session_rx_bytes, 50_000);
        assert_eq!(p.net_endpoints[0].session_tx_bytes, 4_000);
        assert_eq!(p.net_endpoints[0].rx_bps, 25_000.0);
        assert_eq!(p.net_endpoints[0].tx_bps, 2_000.0);
    }

    /// A `KERN_PROCARGS2` area: `argc`, the path, padding, strings.
    fn procargs_area(argc: i32, path: &str, strings: &[&str]) -> Vec<u8> {
        let mut area = argc.to_ne_bytes().to_vec();
        area.extend_from_slice(path.as_bytes());
        area.extend_from_slice(&[0, 0, 0, 0]); // the terminator and padding
        for s in strings {
            area.extend_from_slice(s.as_bytes());
            area.push(0);
        }
        area
    }

    #[test]
    fn procargs_are_split_into_path_and_arguments() {
        let area = procargs_area(
            3,
            "/usr/bin/curl",
            &["curl", "-s", "https://example.com", "HOME=/Users/me"],
        );
        let (args, path) = parse_procargs(&area);
        assert_eq!(path, "/usr/bin/curl");
        assert_eq!(args, ["curl", "-s", "https://example.com"]);
    }

    #[test]
    fn empty_arguments_count_so_that_the_environment_is_never_read() {
        // A process that replaced its command line by a title: argv[0] is the
        // title, the other three arguments are left as empty strings.
        let area = procargs_area(
            4,
            "/usr/local/bin/node",
            &[
                "worker: idle",
                "",
                "",
                "",
                "API_TOKEN=secret.example.com",
                "HOME=/Users/me",
            ],
        );
        let (args, _) = parse_procargs(&area);
        assert_eq!(
            args,
            ["worker: idle"],
            "the environment follows argc strings"
        );
        // And so no host hint can come out of an environment variable.
        assert!(extract_host_hints_from_args("node", &args).is_empty());
    }

    #[test]
    fn malformed_procargs_areas_yield_nothing_made_up() {
        assert_eq!(parse_procargs(&[]), (Vec::new(), String::new()));
        assert_eq!(parse_procargs(&[1, 0]), (Vec::new(), String::new()));
        // What a too-small buffer comes back as: argc and zeros.
        let mut zeros = 7i32.to_ne_bytes().to_vec();
        zeros.resize(4096, 0);
        assert_eq!(parse_procargs(&zeros), (Vec::new(), String::new()));
        // A negative argc, and one larger than the strings that are there.
        let (args, path) = parse_procargs(&procargs_area(-1, "/bin/x", &["x"]));
        assert_eq!((args.len(), path.as_str()), (0, "/bin/x"));
        let (args, _) = parse_procargs(&procargs_area(9, "/bin/x", &["x", "y"]));
        assert_eq!(args, ["x", "y"]);
        // No more than the limit, however many the process has.
        let many: Vec<&str> = std::iter::repeat_n("a", 100).collect();
        let (args, _) = parse_procargs(&procargs_area(100, "/bin/x", &many));
        assert_eq!(args.len(), MAX_PROCARGS);
    }

    #[test]
    fn own_arguments_are_read_in_full_whatever_their_size() {
        let own_pid = std::process::id() as i32;
        let expected: Vec<String> = std::env::args().take(MAX_PROCARGS).collect();
        let mut heap = Vec::new();
        let (args, path) = read_procargs_and_exec(own_pid, &mut heap);
        assert_eq!(args, expected);
        assert!(path.starts_with('/'), "{path}");

        // A child with an argument area far beyond the first buffer.
        let big = "x".repeat(3 * PROCARGS_STACK_BYTES);
        let mut child = std::process::Command::new("/bin/sleep")
            .args(["600", &big])
            .spawn()
            .expect("spawn /bin/sleep");
        // The child is forked first and replaces its arguments on exec.
        let deadline = Instant::now() + Duration::from_secs(10);
        let (args, path) = loop {
            let read = read_procargs_and_exec(child.id() as i32, &mut heap);
            if read.1 == "/bin/sleep" || Instant::now() >= deadline {
                break read;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(path, "/bin/sleep");
        assert_eq!(args, ["/bin/sleep", "600", big.as_str()]);
    }

    #[test]
    fn pid_list_grows_until_every_process_fits() {
        let own_pid = std::process::id() as i32;
        let mut pids = Vec::new();
        let count = list_all_pids(&mut pids);
        assert!(count > 4 && count < pids.len(), "{count} of {}", pids.len());
        assert!(pids[..count].contains(&own_pid));

        // Room for 4 pids is what the kernel fills and reports as stored...
        let mut small = vec![0i32; 4];
        // SAFETY: `small` holds 4 writable pids and that size is passed.
        let stored = unsafe { libc::proc_listallpids(small.as_mut_ptr().cast(), 16) };
        assert_eq!(
            stored, 4,
            "a list cut short comes back full, without an error"
        );

        // ...and from there the list grows until it is no longer full.
        let grown = fill_pid_list(&mut small);
        assert!(grown < small.len(), "{grown} of {}", small.len());
        assert!(small[..grown].contains(&own_pid));
        // Processes start and exit between the two listings.
        assert!(grown.abs_diff(count) < 50, "{grown} against {count}");
    }

    #[test]
    fn a_title_is_a_role_only_when_the_process_names_itself() {
        let ctx = |name: &str, argv0: &str| parse_procargs_context(name, &[argv0.to_string()]);
        assert_eq!(
            ctx("Cursor Helper", "Cursor Helper: fileWatcher [4:bf]"),
            "fileWatcher"
        );
        assert_eq!(ctx("tsserver", "tsserver[6.0.3]: syntax"), "syntax");
        assert_eq!(ctx("sshd", "sshd: me@ttys003"), "me@ttys003");
        // A command line that happens to hold ": ": what follows is the value
        // of a header, not a role, and must not become a label.
        assert_eq!(
            ctx(
                "node",
                "npm exec tool --header Authorization: Bearer s3cr3t"
            ),
            ""
        );
        // A path with a colon in a directory name.
        assert_eq!(ctx("tool", "/Users/me/Project: v2/bin/tool"), "");
        assert_eq!(ctx("", ": x"), "");
    }

    #[test]
    fn reaped_children_are_not_part_of_a_process_cpu_time() {
        let info = RusageInfoV6 {
            ri_user_time: 700,
            ri_system_time: 300,
            ri_child_user_time: 40_000,
            ri_child_system_time: 9_000,
            ..Default::default()
        };
        assert_eq!(info.own_cpu_ticks(), 1_000);
    }

    fn tcp_sock(lport: u16, ip: IpAddr, rx: u64, tx: u64) -> ProcSocketSample {
        ProcSocketSample {
            proto: crate::io_counters::PROTO_TCP,
            local_port: lport,
            remote_ip: ip,
            remote_port: 443,
            scope_iface: String::new(),
            rx_bytes: rx,
            tx_bytes: tx,
        }
    }

    /// One update the way the sampler makes it: with the snapshot its
    /// `nettop` thread last published, read at `read_at` (`None`: not yet).
    fn update_like_the_sampler(
        tracker: &mut ProcessTracker,
        scan: &ProcessScan,
        snapshot: &crate::io_counters::ProcNetSnapshot,
        read_at: Option<Instant>,
        dns: &DnsResolver,
        now: Instant,
    ) -> ProcessReport {
        tracker.update_full(
            scan,
            &snapshot.totals,
            ProcessHwContext {
                dns: Some(dns),
                ..Default::default()
            }
            .with_net_snapshot(snapshot, read_at, true),
            now,
        )
    }

    #[test]
    fn traffic_from_before_the_first_snapshot_is_not_this_sessions() {
        use crate::io_counters::ProcNetSnapshot;
        let at = clock();
        let host: IpAddr = "95.216.10.20".parse().unwrap();
        let dns = DnsResolver::with_entries([(host, Some("files.example.org".into()))]);
        let mut tracker = ProcessTracker::default();

        // The process scan is faster than `nettop`: the first update runs
        // before any snapshot exists.
        let nothing_yet = ProcNetSnapshot::default();
        update_like_the_sampler(
            &mut tracker,
            &scan(&[(42, "sync", 10 * J), (43, "idle", 10 * J)]),
            &nothing_yet,
            None,
            &dns,
            at(0.0),
        );

        // The first snapshot: a download that has been running for an hour.
        let first = ProcNetSnapshot {
            totals: HashMap::from([(42, (5_000_000_000, 80_000_000))]),
            sockets: HashMap::from([(42, vec![tcp_sock(50001, host, 5_000_000_000, 80_000_000)])]),
            unbound: HashMap::new(),
        };
        let report = update_like_the_sampler(
            &mut tracker,
            &scan(&[(42, "sync", 11 * J), (43, "idle", 11 * J)]),
            &first,
            Some(at(0.2)),
            &dns,
            at(0.25),
        );
        let p = row(&report, 42).unwrap();
        assert_eq!(
            (p.session_net_rx_bytes, p.session_net_tx_bytes),
            (0, 0),
            "what the connection carried before macpow started is its baseline"
        );
        assert_eq!(
            (p.net_rx_bps, p.net_tx_bps),
            (0.0, 0.0),
            "and no spike in the rate"
        );
        assert!(p.net_endpoints.is_empty(), "{:?}", p.net_endpoints);
        assert_eq!(report.total_net_bytes, 0);

        // From here on its traffic counts, at the rate of the 2 s between
        // the two snapshots (not of the 1.9 s between the two updates).
        let second = ProcNetSnapshot {
            totals: HashMap::from([
                (42, (5_000_300_000, 80_020_000)),
                // 43 had nothing open before; all of this is new.
                (43, (4_000, 1_000)),
            ]),
            sockets: HashMap::from([
                (42, vec![tcp_sock(50001, host, 5_000_300_000, 80_020_000)]),
                (43, vec![tcp_sock(50002, host, 4_000, 1_000)]),
            ]),
            unbound: HashMap::new(),
        };
        let report = update_like_the_sampler(
            &mut tracker,
            &scan(&[(42, "sync", 12 * J), (43, "idle", 12 * J)]),
            &second,
            Some(at(2.2)),
            &dns,
            at(2.15),
        );
        let p = row(&report, 42).unwrap();
        assert_eq!(
            (p.session_net_rx_bytes, p.session_net_tx_bytes),
            (300_000, 20_000)
        );
        assert_eq!((p.net_rx_bps, p.net_tx_bps), (150_000.0, 10_000.0));
        assert_eq!(p.net_endpoints.len(), 1);
        assert_eq!(p.net_endpoints[0].host, "files.example.org");
        assert_eq!(p.net_endpoints[0].session_rx_bytes, 300_000);
        assert_eq!(p.net_endpoints[0].rx_bps, 150_000.0);
        let idle = row(&report, 43).unwrap();
        assert_eq!(
            (idle.session_net_rx_bytes, idle.session_net_tx_bytes),
            (4_000, 1_000)
        );
        assert_eq!(report.total_net_bytes, 325_000);
    }

    #[test]
    fn bytes_of_unbound_sockets_are_not_given_to_connections_that_closed() {
        use crate::io_counters::ProcNetSnapshot;
        let at = clock();
        let host: IpAddr = "95.216.10.20".parse().unwrap();
        let dns = DnsResolver::with_entries([(host, Some("files.example.org".into()))]);
        let mut tracker = ProcessTracker::default();
        let unbound_udp = |rx: u64, tx: u64| ProcSocketSample {
            proto: crate::io_counters::PROTO_UDP,
            local_port: 5353,
            remote_ip: IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            remote_port: 0,
            scope_iface: String::new(),
            rx_bytes: rx,
            tx_bytes: tx,
        };
        let snapshot = |rx: u64, tx: u64| ProcNetSnapshot {
            totals: HashMap::from([(42, (rx, tx))]),
            sockets: HashMap::new(),
            unbound: HashMap::from([(42, vec![unbound_udp(rx, tx)])]),
        };
        // The fast scan saw a short TCP connection that has closed since.
        let fast = HashMap::from([(
            42,
            vec![FastSocketTuple {
                proto: crate::io_counters::PROTO_TCP,
                local_port: 61002,
                remote_ip: host,
                remote_port: 443,
                scope_iface: String::new(),
            }],
        )]);
        let no_fast = HashMap::new();
        let mut update = |snap: &ProcNetSnapshot, fast, e: u64, stamp: f64| {
            tracker.update_full(
                &scan(&[(42, "resolver", e * J)]),
                &snap.totals,
                ProcessHwContext {
                    dns: Some(&dns),
                    fast_sockets: Some(fast),
                    ..Default::default()
                }
                .with_net_snapshot(snap, Some(at(stamp)), true),
                at(stamp),
            )
        };
        update(&snapshot(900_000, 100_000), &no_fast, 10, 0.0);
        update(&snapshot(900_000, 100_000), &fast, 11, 0.5);
        // All the new bytes are on the unbound UDP socket.
        let report = update(&snapshot(960_000, 104_000), &no_fast, 12, 2.0);

        let p = row(&report, 42).unwrap();
        assert_eq!(
            (p.session_net_rx_bytes, p.session_net_tx_bytes),
            (60_000, 4_000)
        );
        assert_eq!(p.net_endpoints.len(), 1, "{:?}", p.net_endpoints);
        assert_eq!(
            p.net_endpoints[0].host, OTHER_HOSTS_LABEL,
            "UDP bytes to no particular host were booked on a TCP host"
        );
        assert_eq!(p.net_endpoints[0].session_rx_bytes, 60_000);
        assert_eq!(p.net_endpoints[0].session_tx_bytes, 4_000);
    }

    #[test]
    fn without_endpoints_traffic_is_still_counted_but_no_host_is_named() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let ctx = |stamp: f64| ProcessHwContext {
            net_stamp: Some(at(stamp)),
            skip_net_endpoints: true,
            ..Default::default()
        };
        let net0 = HashMap::from([(42, (100_000u64, 50_000u64))]);
        tracker.update_full(&scan(&[(42, "worker", 10 * J)]), &net0, ctx(0.0), at(0.0));
        let net1 = HashMap::from([(42, (130_000u64, 56_000u64))]);
        let report =
            tracker.update_full(&scan(&[(42, "worker", 12 * J)]), &net1, ctx(2.0), at(2.0));

        let p = report.candidates.iter().find(|p| p.pid == 42).unwrap();
        assert_eq!(p.session_net_rx_bytes, 30_000);
        assert_eq!(p.session_net_tx_bytes, 6_000);
        assert_eq!(p.net_rx_bps, 15_000.0);
        // Not even "Other Hosts": the row for bytes no host accounts for is
        // part of the breakdown that was asked not to be made.
        assert!(p.net_endpoints.is_empty(), "{:?}", p.net_endpoints);
    }

    // ── Processes born while the tracker runs ────────────────────────────

    #[test]
    fn a_process_born_between_two_scans_is_counted_from_its_birth() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let sample = |name: &str, start_abstime: u64, joules: f64, cpu_ms: u64| ProcessSample {
            name: name.into(),
            start_abstime,
            energy_nj: (joules * J as f64) as u64,
            cpu_time_ns: cpu_ms * 1_000_000,
            disk_write_bytes: cpu_ms * 10,
            interrupt_wkups: cpu_ms,
            ..Default::default()
        };
        let mut update = |scan: &ProcessScan, scan_abstime: u64, sec: f64| {
            let hw = ProcessHwContext {
                scan_abstime: Some(scan_abstime),
                ..Default::default()
            };
            tracker.update_full(scan, &HashMap::new(), hw, at(sec))
        };
        let candidate = |report: &ProcessReport, pid: i32| {
            report.candidates.iter().find(|p| p.pid == pid).cloned()
        };

        // The first scan begins at 1000 on the kernel's clock. Nothing is
        // known about the time before it, so nobody counts as born in it.
        let first = HashMap::from([(1, sample("old", 990, 50.0, 9_000))]);
        let report = update(&first, 1000, 0.0);
        assert_eq!(report.total_energy_mj, 0.0);

        // By the second scan (begun at 2000): `new` started at 1500 and has
        // used 3 J; `late` started before the first scan and is only seen
        // now (it was unreadable, say): what it used before is not ours.
        let second = HashMap::from([
            (1, sample("old", 990, 51.0, 9_100)),
            (2, sample("new", 1500, 3.0, 400)),
            (3, sample("late", 900, 7.0, 700)),
        ]);
        let report = update(&second, 2000, 1.0);
        let new = candidate(&report, 2).unwrap();
        assert_eq!(new.energy_mj, 3000.0);
        assert_eq!(new.power_w, 3.0, "over the tick it was born in");
        assert_eq!(new.session_cpu_ns, 400_000_000);
        assert_eq!(new.session_disk_write_bytes, 4_000);
        assert_eq!(new.session_wakeups, 400);
        let late = candidate(&report, 3).unwrap();
        assert_eq!((late.energy_mj, late.session_cpu_ns), (0.0, 0));
        assert_eq!(candidate(&report, 1).unwrap().energy_mj, 1000.0);
        assert_eq!(report.total_energy_mj, 4000.0);

        // From then on it is a process like any other: only what is new.
        // `gone` lived and died between two scans and is never seen.
        let third = HashMap::from([
            (1, sample("old", 990, 51.0, 9_100)),
            (2, sample("new", 1500, 4.0, 500)),
            (3, sample("late", 900, 7.5, 750)),
        ]);
        let report = update(&third, 3000, 2.0);
        let new = candidate(&report, 2).unwrap();
        assert_eq!((new.energy_mj, new.session_cpu_ns), (4000.0, 500_000_000));
        assert_eq!(candidate(&report, 3).unwrap().energy_mj, 500.0);
        assert_eq!(report.total_energy_mj, 5500.0);

        // Its pid is taken over by a process born at 3500: a newborn too.
        // `old` calls exec and comes back under another name with the same
        // start time: the same process, and nothing of it is counted twice.
        let fourth = HashMap::from([
            (1, sample("renamed", 990, 51.5, 9_150)),
            (2, sample("new", 3500, 0.25, 30)),
        ]);
        let report = update(&fourth, 4000, 3.0);
        let reused = candidate(&report, 2).unwrap();
        assert_eq!(
            (reused.energy_mj, reused.session_cpu_ns),
            (250.0, 30_000_000)
        );
        let renamed = candidate(&report, 1).unwrap();
        assert_eq!((renamed.name.as_str(), renamed.energy_mj), ("renamed", 0.0));
        assert_eq!(report.total_energy_mj, 5750.0);
    }

    #[test]
    fn without_the_time_of_the_scan_every_newcomer_is_tracked_from_first_sight() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let young = ProcessSample {
            name: "young".into(),
            start_abstime: 1500,
            energy_nj: 3 * J,
            ..Default::default()
        };
        tracker.update(&scan(&[(1, "old", 50 * J)]), at(0.0));
        let mut second = scan(&[(1, "old", 51 * J)]);
        second.insert(2, young);
        let report = tracker.update(&second, at(1.0));
        assert!(row(&report, 2).is_none());
        assert_eq!(report.total_energy_mj, 1000.0);
    }

    // ── Attribution calibrated to the measured rails ─────────────────────
    //
    // The numbers are chosen so that every share is a whole number of
    // nanojoules and every time span a whole second: the results are exact,
    // and are compared with `assert_eq!`.

    const GIB: u64 = 1 << 30;

    /// One update with hardware context and no network counters.
    fn calibrated(
        tracker: &mut ProcessTracker,
        scan: &ProcessScan,
        hw: ProcessHwContext<'_>,
        now: Instant,
    ) -> ProcessReport {
        tracker.update_full(scan, &HashMap::new(), hw, now)
    }

    #[test]
    fn measured_cpu_energy_is_split_by_the_kernels_own_weights() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let sample = |name: &str, energy_nj: u64, penergy_nj: u64| ProcessSample {
            name: name.into(),
            energy_nj,
            penergy_nj,
            ..Default::default()
        };
        let scan_of = |a: (u64, u64), b: (u64, u64)| -> ProcessScan {
            HashMap::from([(1, sample("a", a.0, a.1)), (2, sample("b", b.0, b.1))])
        };
        let rail = |watts: f32| ProcessHwContext {
            soc_cpu_w: watts,
            ..Default::default()
        };

        let first = scan_of((10 * J, 4 * J), (20 * J, 0));
        let report = calibrated(&mut tracker, &first, rail(8.0), at(0.0));
        assert_eq!(report.total_energy_mj, 0.0, "the first update has no tick");

        // The kernel's counters say 3 J for `a`, half of it on P cores, and
        // 1 J for `b`. The rail measured 8 W over this second: twice that.
        let second = scan_of((13 * J, 4 * J + 3 * J / 2), (21 * J, 0));
        let report = calibrated(&mut tracker, &second, rail(8.0), at(1.0));
        let a = row(&report, 1).unwrap();
        assert_eq!(a.cpu_energy_mj, 6000.0);
        assert_eq!((a.pcpu_energy_mj, a.ecpu_energy_mj), (3000.0, 3000.0));
        assert_eq!(a.power_w, 6.0);
        assert_eq!((a.pcpu_power_w, a.ecpu_power_w), (3.0, 3.0));
        let b = row(&report, 2).unwrap();
        assert_eq!(b.cpu_energy_mj, 2000.0);
        assert_eq!((b.pcpu_energy_mj, b.ecpu_energy_mj), (0.0, 2000.0));
        assert_eq!(b.power_w, 2.0);
        assert_eq!(report.total_energy_mj, 8000.0);
        assert_eq!(report.total_power_w, 8.0);
        assert!(
            row(&report, KERNEL_SYNTH_PID).is_none(),
            "every process was readable: nothing is left for a kernel row"
        );

        // Without a measured rail the kernel's own figures are taken as
        // they are: 1 J more for `a`, all of it on E cores.
        let third = scan_of((14 * J, 4 * J + 3 * J / 2), (21 * J, 0));
        let report = calibrated(&mut tracker, &third, rail(0.0), at(2.0));
        let a = row(&report, 1).unwrap();
        assert_eq!(a.cpu_energy_mj, 7000.0);
        assert_eq!((a.pcpu_energy_mj, a.ecpu_energy_mj), (3000.0, 4000.0));
        assert_eq!(report.total_energy_mj, 9000.0);
    }

    #[test]
    fn without_energy_counters_cpu_time_sets_the_weights() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let scan_of = |a_ns: u64, b_ns: u64| -> ProcessScan {
            let sample = |name: &str, cpu_time_ns: u64| ProcessSample {
                name: name.into(),
                cpu_time_ns,
                ..Default::default()
            };
            HashMap::from([(1, sample("a", a_ns)), (2, sample("b", b_ns))])
        };
        let rail = || ProcessHwContext {
            soc_cpu_w: 2.0,
            ..Default::default()
        };
        calibrated(&mut tracker, &scan_of(5_000, 9_000), rail(), at(0.0));
        // 0.3 s and 0.1 s of CPU time; no energy counter moved.
        let report = calibrated(
            &mut tracker,
            &scan_of(5_000 + 300_000_000, 9_000 + 100_000_000),
            rail(),
            at(1.0),
        );
        let a = row(&report, 1).unwrap();
        assert_eq!(a.cpu_energy_mj, 1500.0);
        // Nothing says which cores it ran on, so none of it is called P.
        assert_eq!((a.pcpu_energy_mj, a.ecpu_energy_mj), (0.0, 1500.0));
        assert_eq!(row(&report, 2).unwrap().cpu_energy_mj, 500.0);
        assert_eq!(report.total_energy_mj, 2000.0);
    }

    #[test]
    fn cpu_time_of_unreadable_processes_is_booked_to_the_kernel_row() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let scan_of = |energy_nj: u64, cpu_time_ns: u64| -> ProcessScan {
            let mine = ProcessSample {
                name: "mine".into(),
                energy_nj,
                cpu_time_ns,
                ..Default::default()
            };
            HashMap::from([(1, mine)])
        };
        // Two cores' worth of work on the machine, 4 W on the rail, and
        // three processes that cannot be read.
        let hw = || ProcessHwContext {
            soc_cpu_w: 4.0,
            total_busy_cores: 2.0,
            unreadable_count: 3,
            ..Default::default()
        };
        calibrated(&mut tracker, &scan_of(0, 0), hw(), at(0.0));

        // "mine" runs for half a second of every second: a quarter of the
        // work, so a quarter of the energy. The rest is the kernel row's.
        // Long enough for the power window to slide (it covers 5 s).
        for sec in 1..=8u64 {
            let scan = scan_of(sec * J, sec * 500_000_000);
            let report = calibrated(&mut tracker, &scan, hw(), at(sec as f64));
            let mine = row(&report, 1).unwrap();
            assert_eq!(mine.cpu_energy_mj, 1000.0 * sec as f64);
            assert_eq!(mine.power_w, 1.0, "second {sec}");

            let kernel = row(&report, KERNEL_SYNTH_PID).expect("a row for the rest");
            assert!(kernel.alive);
            assert_eq!(kernel.name, "Kernel & root daemons (3 sys procs)");
            assert_eq!(kernel.cpu_energy_mj, 3000.0 * sec as f64);
            assert_eq!(kernel.ecpu_energy_mj, kernel.cpu_energy_mj);
            // From its first tick on: the row's window begins where that
            // tick began. (It read 0 W, then 6 W, when it began at the
            // tick's end.)
            assert_eq!(kernel.power_w, 3.0, "second {sec}");

            assert_eq!(report.total_energy_mj, 4000.0 * sec as f64);
            assert_eq!(report.total_power_w, 4.0, "second {sec}");
        }
    }

    #[test]
    fn a_tick_in_which_nothing_readable_ran_goes_to_the_kernel_row_or_nowhere() {
        let at = clock();
        let idle = scan(&[(1, "idle", 5 * J)]);
        let hw = |unreadable_count: u32| ProcessHwContext {
            soc_cpu_w: 2.0,
            total_busy_cores: 1.0,
            unreadable_count,
            ..Default::default()
        };

        let mut tracker = ProcessTracker::default();
        calibrated(&mut tracker, &idle, hw(5), at(0.0));
        let report = calibrated(&mut tracker, &idle, hw(5), at(1.0));
        assert!(row(&report, 1).is_none(), "it used nothing");
        assert_eq!(
            row(&report, KERNEL_SYNTH_PID).unwrap().cpu_energy_mj,
            2000.0
        );
        assert_eq!(report.total_energy_mj, 2000.0);

        // With every process readable there is nobody to give it to. It is
        // not made up into a row: the total stays below the rail.
        let mut tracker = ProcessTracker::default();
        calibrated(&mut tracker, &idle, hw(0), at(0.0));
        let report = calibrated(&mut tracker, &idle, hw(0), at(1.0));
        assert!(report.processes.is_empty());
        assert_eq!(report.total_energy_mj, 0.0);
    }

    #[test]
    fn measured_gpu_energy_is_split_by_gpu_time_and_reaches_clients_outside_the_scan() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        // The game's CPU counter never moves: all of its energy is GPU.
        let scanned = scan(&[(10, "game", 5 * J)]);
        // WindowServer (another user's process) is not in the scan; the GPU
        // driver lists it all the same.
        let clients = |game_ns: u64, window_server_ns: Option<u64>| {
            let mut map = HashMap::from([(10, ("game".to_string(), game_ns))]);
            if let Some(ns) = window_server_ns {
                map.insert(400, ("WindowServer".to_string(), ns));
            }
            map
        };
        let mut update = |clients: &HashMap<i32, (String, u64)>, sec: f64| {
            let hw = ProcessHwContext {
                gpu_clients: Some(clients),
                soc_gpu_w: 2.0,
                ..Default::default()
            };
            calibrated(&mut tracker, &scanned, hw, at(sec))
        };

        let report = update(&clients(1_000, Some(7_000)), 0.0);
        assert!(
            report.processes.is_empty(),
            "GPU time from before is not ours"
        );

        // 0.3 s and 0.1 s of GPU time; 2 W on the rail for one second.
        let busy = clients(300_001_000, Some(100_007_000));
        let report = update(&busy, 1.0);
        let game = row(&report, 10).unwrap();
        assert_eq!(game.gpu_energy_mj, 1500.0);
        assert_eq!((game.gpu_power_w, game.cpu_power_w), (1.5, 0.0));
        assert_eq!(game.power_w, 1.5);
        let window_server = row(&report, 400).expect("a client outside the scan");
        assert_eq!(window_server.name, "WindowServer");
        assert!(window_server.alive);
        assert_eq!(window_server.gpu_energy_mj, 500.0);
        assert_eq!(window_server.power_w, 0.5);
        assert_eq!(report.total_energy_mj, 2000.0);
        assert_eq!(report.total_power_w, 2.0);

        // The rail still reads 2 W, but no client's GPU time moved: there
        // is nobody to book it on.
        let report = update(&busy, 2.0);
        assert_eq!(report.total_energy_mj, 2000.0);
        assert_eq!(row(&report, 10).unwrap().gpu_energy_mj, 1500.0);

        // A client that leaves the driver's list keeps its energy and
        // draws nothing; all of the next tick is the game's.
        let report = update(&clients(400_001_000, None), 3.0);
        let window_server = row(&report, 400).unwrap();
        assert!(!window_server.alive);
        assert_eq!(window_server.power_w, 0.0);
        assert_eq!(window_server.gpu_energy_mj, 500.0);
        assert_eq!(row(&report, 10).unwrap().gpu_energy_mj, 3500.0);
        assert_eq!(report.total_energy_mj, 4000.0);
    }

    #[test]
    fn measured_dram_energy_follows_the_footprints_and_the_rest_is_the_kernels() {
        let at = clock();
        let sample = |name: &str, gib: u64| ProcessSample {
            name: name.into(),
            phys_mem_bytes: gib * GIB,
            ..Default::default()
        };
        let two = HashMap::from([(1, sample("small", 1)), (2, sample("large", 3))]);
        let hw = |used_gib: u64, unreadable_count: u32| ProcessHwContext {
            soc_dram_w: 0.5,
            mem_used_bytes: used_gib * GIB,
            unreadable_count,
            ..Default::default()
        };
        let after_one_second = |hw: &dyn Fn() -> ProcessHwContext<'static>| {
            let mut tracker = ProcessTracker::default();
            calibrated(&mut tracker, &two, hw(), at(0.0));
            calibrated(&mut tracker, &two, hw(), at(1.0))
        };

        // 4 of the 8 GiB in use are the two processes'. Every process is
        // readable, so the other half of the rail's 0.5 J has no row.
        let report = after_one_second(&|| hw(8, 0));
        assert_eq!(row(&report, 1).unwrap().dram_energy_mj, 62.5);
        let large = row(&report, 2).unwrap();
        assert_eq!(large.dram_energy_mj, 187.5);
        assert_eq!((large.dram_power_w, large.power_w), (0.1875, 0.1875));
        assert!(row(&report, KERNEL_SYNTH_PID).is_none());
        assert_eq!(report.total_energy_mj, 250.0);

        // With processes that cannot be read, the other half is theirs.
        let report = after_one_second(&|| hw(8, 2));
        assert_eq!(row(&report, 2).unwrap().dram_energy_mj, 187.5);
        let kernel = row(&report, KERNEL_SYNTH_PID).unwrap();
        assert_eq!(kernel.dram_energy_mj, 250.0);
        assert_eq!(kernel.dram_power_w, 0.25);
        assert_eq!(kernel.phys_mem_bytes, 4 * GIB);
        assert_eq!(report.total_energy_mj, 500.0);
        assert_eq!(report.total_power_w, 0.5);

        // Footprints can add up to more than the system counts as used
        // (shared pages count in each). Then they are the whole: no share
        // may come to more than the rail, and none is left over.
        let report = after_one_second(&|| hw(2, 2));
        assert_eq!(row(&report, 1).unwrap().dram_energy_mj, 125.0);
        assert_eq!(row(&report, 2).unwrap().dram_energy_mj, 375.0);
        assert!(row(&report, KERNEL_SYNTH_PID).is_none());
        assert_eq!(report.total_energy_mj, 500.0);
    }

    #[test]
    fn a_process_first_seen_in_a_tick_gets_none_of_that_ticks_dram_energy() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let sample = |name: &str| ProcessSample {
            name: name.into(),
            phys_mem_bytes: 2 * GIB,
            ..Default::default()
        };
        let alone = HashMap::from([(1, sample("old"))]);
        let both = HashMap::from([(1, sample("old")), (2, sample("new"))]);
        let hw = || ProcessHwContext {
            soc_dram_w: 0.5,
            mem_used_bytes: 4 * GIB,
            ..Default::default()
        };
        calibrated(&mut tracker, &alone, hw(), at(0.0));

        // `new` appears with as much memory as `old`. Its share of this
        // tick is not booked on it, and not on `old` either.
        let report = calibrated(&mut tracker, &both, hw(), at(1.0));
        assert_eq!(row(&report, 1).unwrap().dram_energy_mj, 250.0);
        assert!(row(&report, 2).is_none());
        assert_eq!(report.total_energy_mj, 250.0);

        // From the next tick on it is a process like any other, at the
        // power its share really is. (Energy booked at first sight had no
        // time span and showed up here as twice the power.)
        let report = calibrated(&mut tracker, &both, hw(), at(2.0));
        let new = row(&report, 2).unwrap();
        assert_eq!(new.dram_energy_mj, 250.0);
        assert_eq!(new.dram_power_w, 0.25);
        assert_eq!(row(&report, 1).unwrap().dram_power_w, 0.25);
        assert_eq!(report.total_energy_mj, 750.0);
    }

    #[test]
    fn measured_ssd_energy_is_split_by_the_bytes_read_and_written() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        const MIB: u64 = 1 << 20;
        let scan_of = |read: u64, written: u64| -> ProcessScan {
            let sample = |name: &str, disk_read_bytes: u64, disk_write_bytes: u64| ProcessSample {
                name: name.into(),
                disk_read_bytes,
                disk_write_bytes,
                ..Default::default()
            };
            HashMap::from([
                (1, sample("reader", 1_000 + read, 0)),
                (2, sample("writer", 0, 500 + written)),
                (3, sample("idle", 77, 77)),
            ])
        };
        let rail = || ProcessHwContext {
            ssd_w: 1.0,
            ..Default::default()
        };
        calibrated(&mut tracker, &scan_of(0, 0), rail(), at(0.0));

        let report = calibrated(&mut tracker, &scan_of(3 * MIB, MIB), rail(), at(1.0));
        let reader = row(&report, 1).unwrap();
        assert_eq!(reader.ssd_energy_mj, 750.0);
        assert_eq!((reader.ssd_power_w, reader.power_w), (0.75, 0.75));
        assert_eq!(row(&report, 2).unwrap().ssd_energy_mj, 250.0);
        assert!(row(&report, 3).is_none(), "no I/O, no share");
        assert_eq!(report.total_energy_mj, 1000.0);

        // The drive draws its idle power whether or not anyone uses it;
        // a tick without I/O is nobody's.
        let report = calibrated(&mut tracker, &scan_of(3 * MIB, MIB), rail(), at(2.0));
        assert_eq!(report.total_energy_mj, 1000.0);
        assert_eq!(row(&report, 1).unwrap().ssd_energy_mj, 750.0);
    }

    #[test]
    fn the_rows_add_up_to_what_the_rails_measured() {
        let at = clock();
        let mut tracker = ProcessTracker::default();
        let scan_of = |step: u64| -> ProcessScan {
            let app = ProcessSample {
                name: "app".into(),
                energy_nj: step * 3 * J / 2,
                penergy_nj: step * J / 2,
                cpu_time_ns: step * 250_000_000,
                disk_write_bytes: step * 4096,
                phys_mem_bytes: 2 * GIB,
                ..Default::default()
            };
            let helper = ProcessSample {
                name: "helper".into(),
                energy_nj: step * J / 2,
                cpu_time_ns: step * 250_000_000,
                disk_read_bytes: step * 12_288,
                phys_mem_bytes: GIB,
                ..Default::default()
            };
            HashMap::from([(1, app), (2, helper)])
        };
        let mut update = |step: u64| {
            let clients = HashMap::from([
                (1, ("app".to_string(), step * 30_000_000)),
                (400, ("WindowServer".to_string(), step * 10_000_000)),
            ]);
            let hw = ProcessHwContext {
                gpu_clients: Some(&clients),
                soc_cpu_w: 4.0,
                soc_gpu_w: 2.0,
                soc_dram_w: 0.5,
                ssd_w: 1.0,
                total_busy_cores: 1.0,
                mem_used_bytes: 8 * GIB,
                unreadable_count: 7,
                ..Default::default()
            };
            calibrated(&mut tracker, &scan_of(step), hw, at(step as f64))
        };
        update(0);

        // With unreadable processes to take the remainders, every rail's
        // energy has an owner: 4 + 2 + 0.5 + 1 W for each of three seconds.
        let mut report = update(1);
        for step in 2..=3 {
            report = update(step);
        }
        assert_eq!(report.total_energy_mj, 3.0 * 7500.0);
        assert_eq!(report.total_power_w, 7.5);
        let by_rows: f64 = report.candidates.iter().map(|p| p.energy_mj).sum();
        assert_eq!(by_rows, report.total_energy_mj);
        let power_by_rows: f32 = report.candidates.iter().map(|p| p.power_w).sum();
        assert_eq!(power_by_rows, 7.5);

        // And each row's parts are its whole.
        for p in &report.candidates {
            let parts = p.cpu_energy_mj + p.gpu_energy_mj + p.dram_energy_mj + p.ssd_energy_mj;
            assert_eq!(parts, p.energy_mj, "{}", p.name);
            assert_eq!(
                p.pcpu_energy_mj + p.ecpu_energy_mj,
                p.cpu_energy_mj,
                "{}",
                p.name
            );
        }
        // Half of the busy core was the two readable processes' (0.25 s
        // each per second), split 3:1 by their energy counters.
        assert_eq!(row(&report, 1).unwrap().cpu_energy_mj, 4500.0);
        assert_eq!(row(&report, 1).unwrap().pcpu_energy_mj, 1500.0);
        assert_eq!(row(&report, 2).unwrap().cpu_energy_mj, 1500.0);
        assert_eq!(
            row(&report, KERNEL_SYNTH_PID).unwrap().cpu_energy_mj,
            6000.0
        );
    }
}
