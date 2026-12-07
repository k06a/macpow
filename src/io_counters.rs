use crate::process_utils::command_output_timeout;
use crate::types::{DiskInfo, NetworkInfo};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// Cumulative counters of one network interface, as `getifaddrs` reports
/// them: only the low 32 bits of the kernel's 64-bit counters, so the byte
/// counters wrap every 4 GiB. The 64-bit fields of sysctl `NET_RT_IFLIST2`
/// are no way around that: on macOS 27 an ordinary, unentitled process is
/// handed the same low 32 bits there.
#[derive(Clone, Copy, Debug, Default)]
pub struct IfCounters {
    pub bytes_in: u32,
    pub bytes_out: u32,
    pub packets_in: u32,
    pub packets_out: u32,
}

impl IfCounters {
    /// Bytes received and sent since `prev`, an earlier sample of the same
    /// interface.
    fn bytes_since(&self, prev: &IfCounters) -> (u64, u64) {
        // A byte counter that went backwards has normally wrapped, and
        // wrapping subtraction is then the true delta as long as the interface
        // moves less than 4 GiB per sample. The exception is an interface that
        // was re-created under the same name (VPN tunnel restart, dock
        // re-attach): the kernel starts its counters from zero again, and the
        // same subtraction would report up to 4 GiB that never moved. The
        // packet counters tell the two apart: they keep rising across a byte
        // wrap, so one of them going backwards means a re-created interface,
        // and the sample counts as zero. The price is one zero sample each
        // time a packet counter itself wraps, every 2^32 packets. Not caught:
        // a re-created interface that passes both of its old packet counts
        // within one sample.
        if self.packets_in < prev.packets_in || self.packets_out < prev.packets_out {
            return (0, 0);
        }
        (
            self.bytes_in.wrapping_sub(prev.bytes_in) as u64,
            self.bytes_out.wrapping_sub(prev.bytes_out) as u64,
        )
    }
}

pub type NetCounters = HashMap<String, IfCounters>; // iface → counters

#[repr(C)]
struct IfData {
    ifi_type: u8,
    ifi_typelen: u8,
    ifi_physical: u8,
    ifi_addrlen: u8,
    ifi_hdrlen: u8,
    ifi_recvquota: u8,
    ifi_xmitquota: u8,
    ifi_unused1: u8,
    ifi_mtu: u32,
    ifi_metric: u32,
    ifi_baudrate: u32,
    ifi_ipackets: u32,
    ifi_ierrors: u32,
    ifi_opackets: u32,
    ifi_oerrors: u32,
    ifi_collisions: u32,
    ifi_ibytes: u32,
    ifi_obytes: u32,
    ifi_imcasts: u32,
    ifi_omcasts: u32,
    ifi_iqdrops: u32,
    ifi_noproto: u32,
    ifi_recvtiming: u32,
    ifi_xmittiming: u32,
    ifi_lastchange: libc::timeval,
}

/// Read cumulative network counters via getifaddrs (no subprocess).
pub fn read_net_counters() -> NetCounters {
    let mut result = NetCounters::new();
    // SAFETY: `getifaddrs` stores the head of a linked list that this
    // function owns until the `freeifaddrs` at its end; every node, its name
    // and its addresses stay valid until then, and no reference into the
    // list outlives the loop. `ifa_addr` and `ifa_data` are checked for null
    // before use, and for an `AF_LINK` entry `ifa_data` points to the
    // interface's `struct if_data`, whose leading fields `IfData` mirrors.
    unsafe {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut addrs) != 0 {
            return result;
        }
        let mut cur = addrs;
        while !cur.is_null() {
            let entry = &*cur;
            cur = entry.ifa_next;

            if entry.ifa_addr.is_null() || entry.ifa_data.is_null() {
                continue;
            }
            // AF_LINK = 18 on macOS
            if (*entry.ifa_addr).sa_family as i32 != libc::AF_LINK {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(entry.ifa_name).to_string_lossy();
            if name == "lo0" {
                continue;
            }
            let data = &*(entry.ifa_data as *const IfData);
            let ib = data.ifi_ibytes;
            let ob = data.ifi_obytes;
            if ib > 0 || ob > 0 {
                let e = result.entry(name.into_owned()).or_default();
                e.bytes_in = e.bytes_in.max(ib);
                e.bytes_out = e.bytes_out.max(ob);
                e.packets_in = e.packets_in.max(data.ifi_ipackets);
                e.packets_out = e.packets_out.max(data.ifi_opackets);
            }
        }
        libc::freeifaddrs(addrs);
    }
    result
}

/// Compute network rates from two counter snapshots.
pub fn compute_net_rates(prev: &NetCounters, cur: &NetCounters, dt_s: f64) -> NetworkInfo {
    let (bi, bo) = compute_net_deltas(prev, cur);
    rates_from_deltas(bi, bo, dt_s)
}

/// Compute network rates for a single interface.
pub fn compute_net_rates_iface(
    prev: &NetCounters,
    cur: &NetCounters,
    dt_s: f64,
    iface: &str,
) -> NetworkInfo {
    let (bi, bo) = compute_net_deltas_iface(prev, cur, iface);
    rates_from_deltas(bi, bo, dt_s)
}

/// Exact `(bytes_in, bytes_out)` delta across all non-loopback interfaces.
pub fn compute_net_deltas(prev: &NetCounters, cur: &NetCounters) -> (u64, u64) {
    compute_net_deltas_for(prev, cur, |_| true)
}

/// Exact `(bytes_in, bytes_out)` delta for a single interface.
pub fn compute_net_deltas_iface(prev: &NetCounters, cur: &NetCounters, iface: &str) -> (u64, u64) {
    compute_net_deltas_for(prev, cur, |n| n == iface)
}

fn rates_from_deltas(total_in: u64, total_out: u64, dt_s: f64) -> NetworkInfo {
    if dt_s <= 0.0 {
        return NetworkInfo::default();
    }
    NetworkInfo {
        bytes_in_per_sec: total_in as f64 / dt_s,
        bytes_out_per_sec: total_out as f64 / dt_s,
    }
}

fn compute_net_deltas_for(
    prev: &NetCounters,
    cur: &NetCounters,
    filter: impl Fn(&str) -> bool,
) -> (u64, u64) {
    if prev.is_empty() {
        return (0, 0);
    }
    cur.iter()
        .filter(|(iface, _)| filter(iface.as_str()))
        .filter_map(|(iface, c)| prev.get(iface).map(|p| c.bytes_since(p)))
        .fold((0u64, 0u64), |(ai, ao), (di, do_)| (ai + di, ao + do_))
}

/// Cumulative disk byte counters from IOBlockStorageDriver Statistics.
pub type DiskCounters = (u64, u64); // (bytes_read, bytes_written)

/// Read cumulative disk byte counters from IORegistry (no subprocess needed).
pub fn read_disk_counters() -> DiskCounters {
    use crate::cf_utils;
    use crate::iokit_ffi::*;
    // SAFETY: the class name is NUL-terminated, and
    // `IOServiceGetMatchingServices` consumes the matching dictionary. Every
    // entry the iterator returns, the iterator itself and every property
    // dictionary copied from an entry are released exactly once; the
    // `Statistics` dictionary is borrowed from its property dictionary and
    // read before that is released (`cf_utils` checks its type).
    unsafe {
        let matching = IOServiceMatching(b"IOBlockStorageDriver\0".as_ptr() as *const i8);
        if matching.is_null() {
            return (0, 0);
        }
        let mut iter: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
            return (0, 0);
        }
        let mut total_read: u64 = 0;
        let mut total_write: u64 = 0;
        loop {
            let entry = IOIteratorNext(iter);
            if entry == 0 {
                break;
            }
            let mut props = std::ptr::null_mut();
            if IORegistryEntryCreateCFProperties(entry, &mut props, std::ptr::null(), 0) == 0
                && !props.is_null()
            {
                let dict = props as core_foundation_sys::dictionary::CFDictionaryRef;
                let stats = cf_utils::cfdict_get(dict, "Statistics");
                if !stats.is_null() {
                    let sd = stats as core_foundation_sys::dictionary::CFDictionaryRef;
                    total_read += cf_utils::cfdict_get_i64(sd, "Bytes (Read)").unwrap_or(0) as u64;
                    total_write +=
                        cf_utils::cfdict_get_i64(sd, "Bytes (Write)").unwrap_or(0) as u64;
                }
                cf_utils::cf_release(props as _);
            }
            IOObjectRelease(entry);
        }
        IOObjectRelease(iter);
        (total_read, total_write)
    }
}

/// Compute disk rates from two counter snapshots.
pub fn compute_disk_rates(prev: &DiskCounters, cur: &DiskCounters, dt_s: f64) -> DiskInfo {
    if dt_s <= 0.0 {
        return DiskInfo::default();
    }
    DiskInfo {
        read_bytes_per_sec: cur.0.saturating_sub(prev.0) as f64 / dt_s,
        write_bytes_per_sec: cur.1.saturating_sub(prev.1) as f64 / dt_s,
    }
}

// ── Per-process network & remote sockets via nettop + async rDNS ────────────

/// Cumulative per-process network byte counters from nettop.
pub type ProcNetCounters = HashMap<i32, (u64, u64)>; // pid → (rx_bytes, tx_bytes)

/// One socket of a process in `nettop`, with the bytes it has carried. In
/// [`ProcNetSnapshot::sockets`] it has a remote address; in
/// [`ProcNetSnapshot::unbound`] `remote_ip` is unspecified and `remote_port` 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcSocketSample {
    pub proto: u8,
    pub local_port: u16,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
    pub scope_iface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// Combined single-pass `nettop` snapshot: cumulative process totals + per-PID active sockets.
#[derive(Clone, Debug, Default)]
pub struct ProcNetSnapshot {
    pub totals: ProcNetCounters,
    /// Sockets with a remote address, by pid.
    pub sockets: HashMap<i32, Vec<ProcSocketSample>>,
    /// Sockets without a remote address (`udp4 *:5353<->*:*`), by pid, with
    /// `remote_ip` unspecified and `remote_port` 0. Unconnected UDP sockets
    /// talk to any number of hosts, so their bytes belong to no host; they
    /// are listed so that those bytes are not taken for the traffic of
    /// connections that have closed. (They are no small matter: on the
    /// machine this was measured on they held 2.2 GB, against 0.26 GB on
    /// the sockets with an address.)
    pub unbound: HashMap<i32, Vec<ProcSocketSample>>,
}

/// Read per-process cumulative network bytes and active remote sockets via
/// `/usr/bin/nettop -n -L 1 -x -J bytes_in,bytes_out` (single ~45 ms pass, no root needed).
///
/// `None` when `nettop` could not be run, timed out, failed or printed
/// something else than its table. That is not a reading of "no traffic":
/// taken for an empty snapshot it would make every socket look closed, and
/// the next good snapshot would count all of their bytes again.
pub fn read_proc_net_snapshot() -> Option<ProcNetSnapshot> {
    let output = command_output_timeout(
        "/usr/bin/nettop",
        &["-n", "-L", "1", "-x", "-J", "bytes_in,bytes_out"],
        std::time::Duration::from_millis(1000),
    )
    .filter(|o| o.status.success())?;
    parse_nettop_output(&String::from_utf8_lossy(&output.stdout))
}

/// Read per-process cumulative network bytes via `nettop`; empty if it fails.
pub fn read_proc_net_counters() -> ProcNetCounters {
    read_proc_net_snapshot().unwrap_or_default().totals
}

/// Transport of a socket in [`FastSocketTuple::proto`] and
/// [`ProcSocketSample::proto`]. These are macpow's own small codes, not the
/// IP protocol numbers (`IPPROTO_TCP` is 6): compare against these names.
pub const PROTO_TCP: u8 = 1;
/// See [`PROTO_TCP`].
pub const PROTO_UDP: u8 = 2;
/// See [`PROTO_TCP`]. Only `nettop` tells QUIC from other UDP.
pub const PROTO_QUIC: u8 = 3;

fn proto_code(proto: &str) -> u8 {
    if proto.starts_with("tcp") {
        PROTO_TCP
    } else if proto.starts_with("udp") {
        PROTO_UDP
    } else if proto.starts_with("quic") {
        PROTO_QUIC
    } else {
        0
    }
}

/// Parses an endpoint token from `nettop -n`:
/// - IPv4: `192.168.0.173:54105` or `17.188.185.134:5223`
/// - IPv6 (BSD dot port): `fe80::cab:61f2:9287:b45f%en0.65053` or `2606:4700::6812:202f.443`
/// - IPv6 (bracketed): `[2606:4700::6812:202f]:443`
fn parse_nettop_endpoint(raw: &str, is_v6_hint: bool) -> Option<(IpAddr, u16, &str)> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('*') || s == "*:*" || s == "*.*" {
        return None;
    }

    if let Some(rest) = s.strip_prefix('[') {
        let (inside, port_part) = rest.split_once("]:")?;
        let port: u16 = if port_part == "*" {
            0
        } else {
            port_part.parse().ok()?
        };
        let (ip_str, scope) = inside
            .split_once('%')
            .map_or((inside, ""), |(a, sc)| (a, sc));
        let v6: Ipv6Addr = ip_str.parse().ok()?;
        let ip = match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        };
        return Some((ip, port, scope));
    }

    let looks_v6 = is_v6_hint || s.matches(':').count() >= 2;
    if looks_v6 {
        let (addr_part, port_part) = s.rsplit_once('.')?;
        if port_part == "*" {
            return None;
        }
        let port: u16 = port_part.parse().ok()?;
        let (ip_str, scope) = addr_part
            .split_once('%')
            .map_or((addr_part, ""), |(a, sc)| (a, sc));
        if ip_str == "*" {
            return None;
        }
        let v6: Ipv6Addr = ip_str.parse().ok()?;
        let ip = match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        };
        return Some((ip, port, scope));
    }

    let (addr_part, port_part) = s.rsplit_once(':').or_else(|| s.rsplit_once('.'))?;
    if addr_part == "*" || port_part == "*" {
        return None;
    }
    let port: u16 = port_part.parse().ok()?;
    let v4: Ipv4Addr = addr_part.parse().ok()?;
    Some((IpAddr::V4(v4), port, ""))
}

fn parse_local_port(raw: &str, is_v6_hint: bool) -> u16 {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((_, p)) = rest.split_once("]:") {
            return p.parse().unwrap_or(0);
        }
    }
    let sep = if is_v6_hint || s.matches(':').count() >= 2 {
        '.'
    } else {
        ':'
    };
    s.rsplit_once(sep)
        .or_else(|| s.rsplit_once('.'))
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(0)
}

/// Pure parser for `nettop -P -L 1 -n -x -J bytes_in,bytes_out` CSV output.
///
/// `None` if the output does not start with the header of that table (empty
/// output, an error message): there is then no snapshot. A table with a
/// header and no rows is a snapshot of a machine without traffic.
pub fn parse_nettop_output(output: &str) -> Option<ProcNetSnapshot> {
    let mut snap = ProcNetSnapshot::default();
    let mut lines = output.lines();
    let header = lines.next()?;
    let mut hdr = header.split(',').map(str::trim);
    let _first = hdr.next();
    if hdr.next() != Some("bytes_in") || hdr.next() != Some("bytes_out") {
        return None;
    }

    let mut current_pid: Option<i32> = None;

    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let trimmed = line.strip_suffix(',').unwrap_or(line);
        let Some((before_out, out_s)) = trimmed.rsplit_once(',') else {
            continue;
        };
        let Some((ent_s, in_s)) = before_out.rsplit_once(',') else {
            continue;
        };
        let entity = ent_s.trim();
        let rx = in_s.trim().parse::<u64>().unwrap_or(0);
        let tx = out_s.trim().parse::<u64>().unwrap_or(0);

        if entity.is_empty() {
            continue;
        }

        // Child socket rows always contain `<->` (e.g. `tcp4 local<->remote`).
        // Check `<->` BEFORE `.pid` because IPv6 sockets end with `.port`!
        if let Some((lhs, remote_raw)) = entity.split_once("<->") {
            let Some(pid) = current_pid else {
                continue;
            };
            if rx == 0 && tx == 0 {
                continue;
            }
            let (proto_str, local_raw) = lhs.trim().split_once(' ').unwrap_or(("", lhs.trim()));
            let is_v6 = proto_str.ends_with('6');
            let proto = proto_code(proto_str);
            let local_port = parse_local_port(local_raw, is_v6);
            // A row without a remote address (`*:*`, `*.*`) goes to the
            // list of unbound sockets, under the unspecified address.
            let remote = parse_nettop_endpoint(remote_raw, is_v6)
                .filter(|(remote_ip, _, _)| !remote_ip.is_unspecified());
            let (list, (remote_ip, remote_port, scope)) = match remote {
                Some(remote) => (snap.sockets.entry(pid).or_default(), remote),
                None => {
                    let unspecified = if is_v6 {
                        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
                    } else {
                        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
                    };
                    (snap.unbound.entry(pid).or_default(), (unspecified, 0, ""))
                }
            };
            if let Some(existing) = list.iter_mut().find(|s| {
                s.proto == proto
                    && s.local_port == local_port
                    && s.remote_ip == remote_ip
                    && s.remote_port == remote_port
            }) {
                existing.rx_bytes = existing.rx_bytes.saturating_add(rx);
                existing.tx_bytes = existing.tx_bytes.saturating_add(tx);
            } else {
                list.push(ProcSocketSample {
                    proto,
                    local_port,
                    remote_ip,
                    remote_port,
                    scope_iface: scope.to_string(),
                    rx_bytes: rx,
                    tx_bytes: tx,
                });
            }
            continue;
        }

        // Process summary row: `ProcName.PID`
        let Some((name, pid_suffix)) = entity.rsplit_once('.') else {
            current_pid = None;
            continue;
        };
        if name.is_empty() || !pid_suffix.bytes().all(|b| b.is_ascii_digit()) {
            current_pid = None;
            continue;
        }
        let Some(pid) = pid_suffix.parse::<i32>().ok().filter(|&p| p > 0) else {
            current_pid = None;
            continue;
        };
        current_pid = Some(pid);
        if rx > 0 || tx > 0 {
            let e = snap.totals.entry(pid).or_insert((0u64, 0u64));
            e.0 = e.0.saturating_add(rx);
            e.1 = e.1.saturating_add(tx);
        }
    }

    Some(snap)
}

// ── Fast XNU Per-Process Socket Scanner (PROC_PIDFDSOCKETINFO, no subprocess) ──

/// Active remote TCP/UDP socket observed directly via XNU `proc_pidfdinfo`.
///
/// Sampled at 250 ms cadence on active processes so short-lived HTTP/HTTPS/UDP
/// connections that open and close between 2-second `nettop` snapshots are still
/// attributed to their actual remote host instead of `Other Hosts`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FastSocketTuple {
    pub proto: u8,
    pub local_port: u16,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
    pub scope_iface: String,
}

const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
const SOCKET_FDINFO_SIZE: usize = 792;
const SOI_KIND_OFFSET: usize = 256;
const SOI_PROTO_OFFSET: usize = 264;
const SOCKINFO_IN: i32 = 1;
const SOCKINFO_TCP: i32 = 2;
const INI_IPV4: u8 = 0x1;
const INI_IPV6: u8 = 0x2;

#[repr(C, align(8))]
struct SocketFdInfoBuf([u8; SOCKET_FDINFO_SIZE]);

fn iface_index_to_name(ifindex: u16) -> String {
    if ifindex == 0 {
        return String::new();
    }
    let mut buf = [0 as libc::c_char; libc::IF_NAMESIZE];
    // SAFETY: `if_indextoname` writes at most `IF_NAMESIZE` bytes, the size
    // of `buf`, including the terminating NUL.
    let ptr = unsafe { libc::if_indextoname(ifindex as libc::c_uint, buf.as_mut_ptr()) };
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: on success (checked above) `buf` holds a NUL-terminated name;
    // it is also zero-initialised, so a NUL is inside it in any case.
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// Reads all connected remote IPv4/IPv6 sockets of `pid` directly from XNU
/// (`proc_pidinfo(PROC_PIDLISTFDS)` + `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`).
pub fn read_pid_open_sockets(pid: i32) -> Vec<FastSocketTuple> {
    if pid <= 0 {
        return Vec::new();
    }
    let fd_elem = std::mem::size_of::<libc::proc_fdinfo>();
    let mut stack_fds = [libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    }; 256];
    let stack_cap_bytes = (stack_fds.len() * fd_elem) as libc::c_int;
    // SAFETY: the buffer is `stack_cap_bytes` bytes of `proc_fdinfo`, the
    // element type of `PROC_PIDLISTFDS`; the kernel writes at most that many
    // bytes and returns how many it wrote.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            stack_fds.as_mut_ptr().cast(),
            stack_cap_bytes,
        )
    };
    if got <= 0 {
        return Vec::new();
    }

    let mut heap_fds: Vec<libc::proc_fdinfo> = Vec::new();
    let fds: &[libc::proc_fdinfo] = if got < stack_cap_bytes {
        &stack_fds[..(got as usize) / fd_elem]
    } else {
        // SAFETY: a null buffer of size 0 writes nothing; the call returns
        // the size of buffer to bring.
        let total_bytes =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if total_bytes <= 0 {
            &stack_fds[..(got as usize) / fd_elem]
        } else {
            let count = (total_bytes as usize) / fd_elem + 16;
            heap_fds.resize(
                count,
                libc::proc_fdinfo {
                    proc_fd: 0,
                    proc_fdtype: 0,
                },
            );
            // SAFETY: as for the first call, with the heap buffer and its
            // size in bytes.
            let got2 = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDLISTFDS,
                    0,
                    heap_fds.as_mut_ptr().cast(),
                    (heap_fds.len() * fd_elem) as libc::c_int,
                )
            };
            if got2 <= 0 {
                return Vec::new();
            }
            &heap_fds[..((got2 as usize) / fd_elem).min(heap_fds.len())]
        }
    };

    let mut out = Vec::new();
    let mut sbuf = SocketFdInfoBuf([0u8; SOCKET_FDINFO_SIZE]);
    for fd in fds {
        if fd.proc_fdtype != libc::PROX_FDTYPE_SOCKET as u32 {
            continue;
        }
        // SAFETY: `sbuf` is `SOCKET_FDINFO_SIZE` writable bytes, aligned as
        // `struct socket_fdinfo` requires, and that size is passed. A result
        // of any other size is discarded below; the bytes are then read with
        // bounds-checked indexing only.
        let sgot = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDSOCKETINFO,
                (&raw mut sbuf).cast(),
                SOCKET_FDINFO_SIZE as libc::c_int,
            )
        };
        if sgot as usize != SOCKET_FDINFO_SIZE {
            continue;
        }
        let b = &sbuf.0;
        let kind = i32::from_ne_bytes([
            b[SOI_KIND_OFFSET],
            b[SOI_KIND_OFFSET + 1],
            b[SOI_KIND_OFFSET + 2],
            b[SOI_KIND_OFFSET + 3],
        ]);
        let proto = match kind {
            SOCKINFO_TCP => PROTO_TCP,
            SOCKINFO_IN => PROTO_UDP,
            _ => continue,
        };

        // Both `pri_in` (`SOCKINFO_IN`) and `pri_tcp.tcpsi_ini` (`SOCKINFO_TCP`)
        // begin with `struct in_sockinfo` at `SOI_PROTO_OFFSET` (264).
        let ini = &b[SOI_PROTO_OFFSET..SOI_PROTO_OFFSET + 80];
        let fport_raw = i32::from_ne_bytes([ini[0], ini[1], ini[2], ini[3]]);
        let remote_port = u16::from_be(fport_raw as u16);
        if remote_port == 0 {
            continue;
        }
        let lport_raw = i32::from_ne_bytes([ini[4], ini[5], ini[6], ini[7]]);
        let local_port = u16::from_be(lport_raw as u16);
        let vflag = ini[24];

        let (remote_ip, scope_iface) = if (vflag & INI_IPV4) != 0 {
            // `ina_46.i46a_addr4` sits at offset 32 + 12 = 44 within `in_sockinfo`.
            let v4 = Ipv4Addr::new(ini[44], ini[45], ini[46], ini[47]);
            if v4.is_unspecified() {
                continue;
            }
            (IpAddr::V4(v4), String::new())
        } else if (vflag & INI_IPV6) != 0 {
            let Ok(octets) = <[u8; 16]>::try_from(&ini[32..48]) else {
                continue;
            };
            let v6 = Ipv6Addr::from(octets);
            let ip = match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => IpAddr::V6(v6),
            };
            if ip.is_unspecified() {
                continue;
            }
            let scope = if let IpAddr::V6(addr6) = ip {
                if (addr6.segments()[0] & 0xffc0) == 0xfe80 {
                    // `insi_v6.in6_ifindex` sits at offset 68 + 8 = 76 within `in_sockinfo`.
                    let ifidx = u16::from_ne_bytes([ini[76], ini[77]]);
                    iface_index_to_name(ifidx)
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            (ip, scope)
        } else {
            continue;
        };

        let tup = FastSocketTuple {
            proto,
            local_port,
            remote_ip,
            remote_port,
            scope_iface,
        };
        if !out.contains(&tup) {
            out.push(tup);
        }
    }
    out
}

/// Scans open remote sockets for `pids` via XNU `proc_pidfdinfo` and pre-warms
/// `dns` on newly discovered remote IPs so reverse-DNS resolves ahead of `nettop`.
pub fn read_fast_sockets_for_pids(
    pids: &[i32],
    dns: Option<&DnsResolver>,
) -> HashMap<i32, Vec<FastSocketTuple>> {
    let mut map = HashMap::new();
    for &pid in pids {
        let socks = read_pid_open_sockets(pid);
        if !socks.is_empty() {
            if let Some(resolver) = dns {
                for s in &socks {
                    resolver.warm_ip(s.remote_ip);
                }
            }
            map.insert(pid, socks);
        }
    }
    map
}

// ── Host Hints from `argv`, `/etc/hosts`, and `~/.ssh/config` ───────────────

const DISALLOWED_FILE_TLDS: &[&str] = &[
    "app",
    "bak",
    "bin",
    "bundle",
    "bz2",
    "c",
    "car",
    "cc",
    "cer",
    "cfg",
    "cjs",
    "conf",
    "cpp",
    "cpuprofile",
    "crt",
    "cs",
    "css",
    "csv",
    "dat",
    "db",
    "der",
    "dll",
    "dmg",
    "dylib",
    "env",
    "exe",
    "framework",
    "gif",
    "go",
    "graphql",
    "gz",
    "h",
    "heapsnapshot",
    "hpp",
    "htm",
    "html",
    "icns",
    "ico",
    "ini",
    "iso",
    "java",
    "jpeg",
    "jpg",
    "js",
    "json",
    "jsonl",
    "jsx",
    "kext",
    "key",
    "kt",
    "less",
    "local",
    "lock",
    "log",
    "lua",
    "m",
    "map",
    "md",
    "min",
    "mjs",
    "mm",
    "mov",
    "nib",
    "node",
    "pdf",
    "pem",
    "php",
    "pid",
    "pkg",
    "pl",
    "plist",
    "png",
    "proto",
    "pub",
    "py",
    "pyc",
    "rb",
    "rs",
    "scss",
    "sh",
    "so",
    "sock",
    "sql",
    "sqlite",
    "sqlite3",
    "strings",
    "svg",
    "swift",
    "swp",
    "tar",
    "tgz",
    "tmp",
    "toml",
    "ts",
    "tsv",
    "tsx",
    "txt",
    "wasm",
    "webp",
    "xml",
    "xz",
    "yaml",
    "yml",
    "zig",
    "zip",
    "zst",
];

/// Validates whether `raw` is a plausible DNS domain rather than a local script
/// filename (`index.js`, `deploy.sh`), version string (`v1.2.3`), or macOS
/// reverse-DNS Mach service identifier (`network.mojom.NetworkService`).
pub fn is_plausible_domain_hint(raw: &str, from_url_authority: bool) -> Option<String> {
    let trimmed = raw
        .trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';'
            )
        })
        .trim_end_matches('.');
    if trimmed.len() < 4 || trimmed.len() > 253 || !trimmed.contains('.') {
        return None;
    }
    if !from_url_authority && trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.parse::<IpAddr>().is_ok()
        || lower.contains("..")
    {
        return None;
    }

    let labels: Vec<&str> = lower.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for lbl in &labels {
        if lbl.is_empty()
            || lbl.len() > 63
            || lbl.starts_with('-')
            || lbl.ends_with('-')
            || !lbl
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    let tld = *labels.last()?;
    if tld.len() < 2 || tld.len() > 16 || !tld.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }

    if !from_url_authority {
        if labels.len() >= 3
            && matches!(
                labels[0],
                "com" | "org" | "net" | "edu" | "gov" | "mil" | "apple" | "mojom"
            )
        {
            return None;
        }
        if tld == "sh" {
            if labels.len() < 3 {
                return None;
            }
        } else if DISALLOWED_FILE_TLDS.binary_search(&tld).is_ok() {
            return None;
        }
    }

    Some(lower)
}

fn strip_host_port(authority: &str) -> &str {
    let after_at = authority.rsplit_once('@').map_or(authority, |(_, rhs)| rhs);
    if after_at.starts_with('[') {
        return "";
    }
    match after_at.split_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => h,
        Some((h, _)) => h,
        None => after_at,
    }
}

/// Extracts network domain and SSH host-alias hints from a process's `argv`.
///
/// Captures URLs (`https://api2.cursor.sh/...`, `--endpoint=https://api.fireflies.ai/mcp`,
/// `wss://...`), `user@host` / `git@github.com:org/repo` targets, explicit
/// `--host`/`--server` flags, and positional arguments of network CLI tools
/// (`ssh`, `scp`, `sftp`, `curl`, `wget`, `ping`, `nc`, `mcp-remote`, `cloudflared`).
pub fn extract_host_hints_from_args(proc_name: &str, args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |h: String| {
        if !out.contains(&h) && out.len() < 8 {
            out.push(h);
        }
    };

    let bin = proc_name.rsplit('/').next().unwrap_or(proc_name);
    let is_ssh_like = matches!(bin, "ssh" | "scp" | "sftp" | "autossh" | "mosh-client");
    let is_net_cli = is_ssh_like
        || matches!(
            bin,
            "curl"
                | "wget"
                | "ping"
                | "ping6"
                | "nc"
                | "ncat"
                | "socat"
                | "telnet"
                | "dig"
                | "host"
                | "nslookup"
                | "mtr"
                | "traceroute"
                | "cloudflared"
                | "ngrok"
                | "websocat"
                | "mcp-remote"
        );

    let mut expect_host_next = false;
    // For ssh-like tools: whether this argument is the value of the option
    // before it, and how many positional arguments came before this one.
    let mut ssh_value_follows = false;
    let mut ssh_positionals = 0usize;
    for (idx, arg) in args.iter().enumerate() {
        if expect_host_next {
            expect_host_next = false;
            let cand = strip_host_port(arg.trim());
            if let Some(dom) = is_plausible_domain_hint(cand, true) {
                push_unique(dom);
            }
            continue;
        }

        if idx > 0
            && matches!(
                arg.as_str(),
                "--host" | "--hostname" | "--server" | "--endpoint" | "--connect" | "--domain"
            )
        {
            expect_host_next = true;
            continue;
        }

        // 1. Scan for `scheme://authority` substrings anywhere inside the argument
        let mut rest = arg.as_str();
        while let Some(pos) = rest.find("://") {
            let scheme_part = &rest[..pos];
            let scheme = scheme_part
                .rsplit_once(|c: char| !c.is_ascii_alphanumeric() && c != '+' && c != '-')
                .map_or(scheme_part, |(_, s)| s)
                .to_ascii_lowercase();
            let after = &rest[pos + 3..];
            let end = after
                .find([
                    '/', '?', '#', ' ', '\t', '\n', '"', '\'', ')', ']', ',', ';',
                ])
                .unwrap_or(after.len());
            let authority = &after[..end];
            if matches!(
                scheme.as_str(),
                "http"
                    | "https"
                    | "ws"
                    | "wss"
                    | "ssh"
                    | "sftp"
                    | "git"
                    | "git+ssh"
                    | "git+https"
                    | "ftp"
                    | "ftps"
                    | "socks5"
                    | "socks5h"
                    | "postgres"
                    | "postgresql"
                    | "mysql"
                    | "redis"
                    | "rediss"
                    | "mongodb"
                    | "grpc"
                    | "grpcs"
            ) {
                let host = strip_host_port(authority);
                if let Some(dom) = is_plausible_domain_hint(host, true) {
                    push_unique(dom);
                }
            }
            rest = &after[end..];
        }

        if idx == 0 {
            continue;
        }

        // 2. `--host=foo.example.com` / `--endpoint=foo.example.com:443`
        for pfx in &[
            "--host=",
            "--hostname=",
            "--server=",
            "--endpoint=",
            "--connect=",
            "--domain=",
        ] {
            if let Some(val) = arg.strip_prefix(pfx) {
                if !val.contains("://") {
                    let host = strip_host_port(val);
                    if let Some(dom) = is_plausible_domain_hint(host, true) {
                        push_unique(dom);
                    }
                }
            }
        }

        // 3. ssh, scp, sftp: only the argument in the host position names a
        //    host. Everything else on such a command line is a local file, a
        //    remote command or the value of an option (`scp backup.zip host:`,
        //    `ssh -i deploy.pem prod tail -f app.log`), and a hint made of it
        //    would be sent to the DNS resolver as a name to look up.
        if is_ssh_like {
            let is_option_value = std::mem::take(&mut ssh_value_follows);
            if arg.starts_with('-') {
                ssh_value_follows = ssh_option_takes_value(bin, arg);
                continue;
            }
            if is_option_value {
                continue;
            }
            let position = ssh_positionals;
            ssh_positionals += 1;
            if let Some(host) = ssh_host_argument(bin, arg, position) {
                if let Some(dom) = is_plausible_domain_hint(host, true) {
                    push_unique(dom);
                } else if is_valid_ssh_alias(host) {
                    push_unique(host.to_ascii_lowercase());
                }
            }
            continue;
        }

        // 4. `user@host` or `git@github.com:org/repo.git` (excluding npm `@scope/pkg`)
        if !arg.starts_with('-') && !arg.starts_with('@') && !arg.contains("://") {
            if let Some((user, rhs)) = arg.split_once('@') {
                if !user.is_empty()
                    && !user.contains('/')
                    && user
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                {
                    let host_part = rhs.split([':', '/']).next().unwrap_or(rhs);
                    if let Some(dom) = is_plausible_domain_hint(host_part, false) {
                        push_unique(dom);
                    }
                }
            } else if is_net_cli && !arg.contains('/') {
                let host_part = strip_host_port(arg);
                if let Some(dom) = is_plausible_domain_hint(host_part, false) {
                    push_unique(dom);
                }
            }
        }
    }

    out
}

/// Whether the ssh-family option `arg` takes its value from the next
/// argument: its last letter is an option with a value (`-p 22`, `-vp 22`),
/// and no value is attached to it (`-p22`).
fn ssh_option_takes_value(bin: &str, arg: &str) -> bool {
    // From the SYNOPSIS of ssh(1), scp(1) and sftp(1); autossh adds `-M`.
    let with_value: &[u8] = match bin {
        "scp" => b"cDFiJloPSX",
        "sftp" => b"BbcDFiJloPRSsX",
        _ => b"BbcDEeFIiJLlMmOoPpQRSWw",
    };
    let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) else {
        return false;
    };
    match flags.bytes().position(|flag| with_value.contains(&flag)) {
        Some(at) => at + 1 == flags.len(),
        None => false,
    }
}

/// The host named by positional argument number `position` of an ssh-family
/// command line, if that argument is in a host position:
/// `ssh [user@]host command…`, `sftp [user@]host[:path]`, and for scp every
/// `[user@]host:path` (a positional without a colon is a local file there).
fn ssh_host_argument<'a>(bin: &str, arg: &'a str, position: usize) -> Option<&'a str> {
    if arg.contains("://") || arg.starts_with('[') {
        // URLs are read by the scheme scan; a bracketed address is no name.
        return None;
    }
    let spec = match bin {
        "scp" => {
            let (remote, _path) = arg.split_once(':')?;
            // `./a:b` and `dir/a:b` are local files whose name has a colon.
            (!remote.contains('/')).then_some(remote)?
        }
        _ if position > 0 => return None,
        _ => arg.split_once(':').map_or(arg, |(remote, _path)| remote),
    };
    let host = spec.rsplit_once('@').map_or(spec, |(_user, host)| host);
    (!host.is_empty() && !host.contains('/')).then_some(host)
}

fn is_valid_ssh_alias(s: &str) -> bool {
    s.len() >= 2
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Parses static `IP -> hostname` entries from `/etc/hosts`, ignoring loopback,
/// unspecified (`0.0.0.0`) sinkholes, broadcast, and link-local lines.
pub fn parse_etc_hosts(content: &str) -> Vec<(IpAddr, String)> {
    let mut out = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut cols = line.split_whitespace();
        let Some(ip_tok) = cols.next() else {
            continue;
        };
        let Ok(ip) = ip_tok.parse::<IpAddr>() else {
            continue;
        };
        if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        if let IpAddr::V4(v4) = ip {
            if v4 == Ipv4Addr::BROADCAST || v4.is_link_local() {
                continue;
            }
        }
        if let IpAddr::V6(v6) = ip {
            if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                continue;
            }
        }
        for name_tok in cols {
            let clean = name_tok.trim().trim_end_matches('.').to_ascii_lowercase();
            if clean.is_empty() || clean == "localhost" || clean == "broadcasthost" {
                continue;
            }
            out.push((ip, clean));
            break;
        }
    }
    out
}

/// Parsed host entry from `~/.ssh/config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConfigEntry {
    pub alias: String,
    pub hostname: String,
}

/// Parses concrete `Host <alias>` -> `HostName <ip_or_domain>` mappings from `~/.ssh/config`.
pub fn parse_ssh_config(content: &str) -> Vec<SshConfigEntry> {
    let mut out = Vec::new();
    let mut current_aliases: Vec<String> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((key_raw, rest_raw)) = line
            .split_once(|c: char| c.is_ascii_whitespace() || c == '=')
            .map(|(k, r)| (k.trim(), r.trim_start_matches([' ', '\t', '=']).trim()))
        else {
            continue;
        };
        if rest_raw.is_empty() {
            continue;
        }
        if key_raw.eq_ignore_ascii_case("host") {
            current_aliases = rest_raw
                .split_whitespace()
                .filter(|pat| !pat.contains(['*', '?', '!']) && is_valid_ssh_alias(pat))
                .map(|pat| pat.to_ascii_lowercase())
                .collect();
        } else if key_raw.eq_ignore_ascii_case("match") {
            current_aliases.clear();
        } else if key_raw.eq_ignore_ascii_case("hostname") && !current_aliases.is_empty() {
            let target = rest_raw
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"')
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if !target.is_empty() && !target.contains('%') {
                for alias in &current_aliases {
                    out.push(SshConfigEntry {
                        alias: alias.clone(),
                        hostname: target.clone(),
                    });
                }
            }
        }
    }
    out
}

// ── Non-blocking Reverse-DNS, Forward-Hint & ASN Domain Resolution ──────────

/// Label used to group unrecognized raw-IP endpoints and unattributed process traffic.
pub const OTHER_HOSTS_LABEL: &str = "Other Hosts";

/// Reverse lookups whose answer is kept.
const MAX_DNS_CACHE: usize = 1024;
/// Lookups, reverse and forward together, that may wait for the worker.
const MAX_DNS_QUEUE: usize = 256;
/// Forward lookups (names from command lines) whose answer is kept.
const MAX_FORWARD_DOMAINS: usize = 512;

/// A map of at most `cap` entries. A new key arriving at a full map makes
/// room by dropping the entries that were used longest ago.
struct LruMap<K, V> {
    entries: HashMap<K, (V, u64)>,
    cap: usize,
    /// Counts the uses; an entry's stamp is the count at its last use.
    clock: u64,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            cap,
            clock: 0,
        }
    }

    fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Looks `key` up and marks its entry as used just now.
    fn get(&mut self, key: &K) -> Option<&V> {
        self.clock += 1;
        let now = self.clock;
        self.entries.get_mut(key).map(|(value, used)| {
            *used = now;
            &*value
        })
    }

    /// Stores `value` under `key`. A new key at a full map first drops the
    /// least recently used eighth of the entries that `evictable` accepts (a
    /// batch, so that a full map does not search for a victim on every
    /// insert). Returns `false`, storing nothing, when the map is full and
    /// none of its entries may go.
    fn insert(&mut self, key: K, value: V, evictable: impl Fn(&V) -> bool) -> bool {
        self.clock += 1;
        if self.entries.len() >= self.cap && !self.entries.contains_key(&key) {
            let mut candidates: Vec<(u64, K)> = self
                .entries
                .iter()
                .filter(|(_, (value, _))| evictable(value))
                .map(|(key, (_, used))| (*used, key.clone()))
                .collect();
            if candidates.is_empty() {
                return false;
            }
            let count = (self.cap / 8).clamp(1, candidates.len());
            candidates.select_nth_unstable_by_key(count - 1, |(used, _)| *used);
            for (_, old) in &candidates[..count] {
                self.entries.remove(old);
            }
        }
        self.entries.insert(key, (value, self.clock));
        true
    }
}

#[derive(Clone, Debug)]
enum DnsEntry {
    /// A lookup for this address is in the queue or with the worker.
    Pending,
    Resolved(Option<String>),
}

impl DnsEntry {
    /// An answer can be dropped and asked for again; a pending entry is what
    /// keeps a second lookup for the same address out of the queue.
    fn is_resolved(&self) -> bool {
        matches!(self, Self::Resolved(_))
    }
}

#[derive(Clone, Debug)]
enum ForwardEntry {
    /// A lookup for this name is in the queue or with the worker.
    Pending,
    Resolved {
        label: String,
        ips: Vec<IpAddr>,
    },
}

impl ForwardEntry {
    fn is_resolved(&self) -> bool {
        matches!(self, Self::Resolved { .. })
    }
}

/// Whether `ip` belongs to a network of the user's own: RFC 1918, the
/// carrier-grade NAT range of RFC 6598 (also used by Tailscale), IPv4
/// link-local and broadcast, IPv6 unique-local and link-local.
fn is_private_addr(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_link_local()
                || v4 == Ipv4Addr::BROADCAST
                || (o[0] == 100 && (64..=127).contains(&o[1]))
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00
        }
    }
}

/// Whether a reverse (PTR) lookup may be sent for `ip`.
///
/// A lookup is a DNS query to the resolver the system is configured with,
/// which thereby learns the address. None is sent for an address that has no
/// public name (loopback, unspecified, multicast), for the ranges the built-in
/// table already names, and for private addresses: the machines of the user's
/// own network are named by `/etc/hosts`, `~/.ssh/config` and command-line
/// hints, and one without such a name is labelled by its address
/// ([`lan_or_vpn_fallback_label`]).
fn wants_reverse_lookup(ip: IpAddr) -> bool {
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_private_addr(ip))
        && well_known_ip_domain(ip).is_none()
}

#[derive(Clone, Debug)]
enum DnsTask {
    SeedLocalConfigs,
    Reverse(IpAddr),
    Forward {
        key: String,
        domain: String,
        label: String,
    },
}

struct DnsState {
    /// Reverse lookups, answered or on their way.
    cache: LruMap<IpAddr, DnsEntry>,
    /// Static or SSH-configured machine-wide `IP -> label` hints (`/etc/hosts`, `~/.ssh/config`).
    local_hints_by_ip: HashMap<IpAddr, String>,
    /// Unresolved SSH `alias -> (display_label, target_domain)` loaded lazily from `~/.ssh/config`
    /// so we never issue network DNS queries on startup for unused SSH hosts.
    lazy_ssh_by_alias: HashMap<String, (String, String)>,
    /// Forward-resolved `domain_or_alias -> (display_label, resolved_ips)` cache for per-process `argv` hints.
    forward_by_key: LruMap<String, ForwardEntry>,
}

struct DnsShared {
    state: Mutex<DnsState>,
    queue: Mutex<VecDeque<DnsTask>>,
    cv: Condvar,
}

/// Non-blocking DNS & host-hint resolver backed by at most one background lookup thread.
#[derive(Clone)]
pub struct DnsResolver {
    shared: Arc<DnsShared>,
    spawn_worker: bool,
    /// Label an address that has no name by the address itself instead of
    /// folding it into [`OTHER_HOSTS_LABEL`]: for a resolver that will never
    /// learn the name ([`DnsResolver::offline`]).
    name_by_address: bool,
}

impl DnsState {
    fn new() -> Self {
        Self {
            cache: LruMap::new(MAX_DNS_CACHE),
            local_hints_by_ip: HashMap::new(),
            lazy_ssh_by_alias: HashMap::new(),
            forward_by_key: LruMap::new(MAX_FORWARD_DOMAINS),
        }
    }
}

impl DnsResolver {
    /// Process-wide non-blocking background resolver (automatically seeds `/etc/hosts` and `~/.ssh/config`).
    ///
    /// What it sends, through the system resolver (`mDNSResponder`): a
    /// reverse lookup for each public remote address a scanned process is
    /// connected to (see [`wants_reverse_lookup`] for what is left out), and
    /// a forward lookup for each host name found on a command line
    /// ([`extract_host_hints_from_args`]). Nothing is sent to any host of
    /// macpow's own; a front end that does not show per-host traffic leaves
    /// the resolver unused (`SamplerOptions::process_net_endpoints`).
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<DnsResolver> = OnceLock::new();
        GLOBAL.get_or_init(|| {
            let resolver = Self::with_queue([DnsTask::SeedLocalConfigs]);
            let worker_shared = Arc::clone(&resolver.shared);
            let _ = std::thread::Builder::new()
                .name("macpow-rdns".into())
                .spawn(move || dns_worker_loop(worker_shared));
            resolver
        })
    }

    /// Process-wide resolver that asks nobody: no reverse and no forward
    /// lookup is ever queued, and there is no worker thread to send one.
    ///
    /// Names still come from what is on this machine: `/etc/hosts`, the
    /// addresses in `~/.ssh/config` (read once, here), and the built-in
    /// table of well-known address ranges. An address none of them names is
    /// shown as the address. Host names on command lines and SSH aliases
    /// that point at a name are not used: matching them to an address takes
    /// the forward lookup this resolver does not make.
    pub fn offline() -> &'static Self {
        static OFFLINE: OnceLock<DnsResolver> = OnceLock::new();
        OFFLINE.get_or_init(|| {
            let mut resolver = Self::with_entries([]);
            resolver.name_by_address = true;
            seed_local_host_configs(&resolver.shared);
            resolver
        })
    }

    /// A resolver that queues lookups like the global one; whether anything
    /// takes them from the queue is up to the caller.
    fn with_queue(tasks: impl IntoIterator<Item = DnsTask>) -> Self {
        Self {
            shared: Arc::new(DnsShared {
                state: Mutex::new(DnsState::new()),
                queue: Mutex::new(tasks.into_iter().collect()),
                cv: Condvar::new(),
            }),
            spawn_worker: true,
            name_by_address: false,
        }
    }

    /// Queues a reverse lookup of `ip` and marks the address as pending.
    ///
    /// Does neither when the queue is full: an address marked pending with no
    /// lookup on its way would never be asked about again, since a pending
    /// entry is what keeps later calls from queueing it. Left unmarked, it is
    /// queued by the next call that finds room.
    ///
    /// The queue lock is taken while the state lock is held, never the other
    /// way round: the worker releases the queue before it locks the state.
    /// Holding the state until the entry is marked also keeps the worker's
    /// answer from being overwritten by the pending mark.
    fn queue_reverse(&self, st: &mut DnsState, ip: IpAddr) {
        let Ok(mut queue) = self.shared.queue.lock() else {
            return;
        };
        if queue.len() >= MAX_DNS_QUEUE {
            return;
        }
        if !st
            .cache
            .insert(ip, DnsEntry::Pending, DnsEntry::is_resolved)
        {
            return;
        }
        queue.push_back(DnsTask::Reverse(ip));
        drop(queue);
        self.shared.cv.notify_one();
    }

    /// Deterministic offline resolver pre-seeded with `(ip, ptr_hostname)` pairs (never spawns threads).
    pub fn with_entries(entries: impl IntoIterator<Item = (IpAddr, Option<String>)>) -> Self {
        Self::with_entries_and_hints(entries, [], [])
    }

    /// Deterministic offline resolver pre-seeded with reverse PTRs, `/etc/hosts` IP hints,
    /// and per-process forward `(domain_key, display_label, ips)` mappings.
    pub fn with_entries_and_hints(
        entries: impl IntoIterator<Item = (IpAddr, Option<String>)>,
        local_ip_hints: impl IntoIterator<Item = (IpAddr, String)>,
        forward_hints: impl IntoIterator<Item = (String, String, Vec<IpAddr>)>,
    ) -> Self {
        let mut st = DnsState::new();
        for (ip, host) in entries {
            let norm = host.and_then(|h| normalize_ptr_hostname(&h));
            st.cache
                .insert(ip, DnsEntry::Resolved(norm), DnsEntry::is_resolved);
        }
        st.local_hints_by_ip = local_ip_hints.into_iter().collect();
        for (key, label, ips) in forward_hints {
            st.forward_by_key.insert(
                key.to_ascii_lowercase(),
                ForwardEntry::Resolved { label, ips },
                ForwardEntry::is_resolved,
            );
        }
        Self {
            shared: Arc::new(DnsShared {
                state: Mutex::new(st),
                queue: Mutex::new(VecDeque::new()),
                cv: Condvar::new(),
            }),
            spawn_worker: false,
            name_by_address: false,
        }
    }

    /// Enqueues non-blocking background reverse-DNS warming for `ip` if a
    /// lookup may be sent for it ([`wants_reverse_lookup`]) and it is neither
    /// cached nor named by a local hint.
    pub fn warm_ip(&self, ip: IpAddr) {
        if !self.spawn_worker || !wants_reverse_lookup(ip) {
            return;
        }
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.cache.contains_key(&ip) || st.local_hints_by_ip.contains_key(&ip) {
            return;
        }
        self.queue_reverse(&mut st, ip);
    }

    /// Enqueues non-blocking forward DNS lookups for domains (or `~/.ssh/config` aliases)
    /// extracted from a live process's `argv`.
    ///
    /// As with reverse lookups, a name is marked pending only together with
    /// its lookup entering the queue; with the queue full the rest of
    /// `domains` is left for a later call.
    pub fn hint_domains(&self, domains: &[String]) {
        if !self.spawn_worker || domains.is_empty() {
            return;
        }
        let mut queued = false;
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        for dom in domains {
            let key = dom.to_ascii_lowercase();
            if st.forward_by_key.contains_key(&key) {
                continue;
            }
            let (domain, label) =
                if let Some((label, target_domain)) = st.lazy_ssh_by_alias.get(&key).cloned() {
                    (target_domain, label)
                } else if key.contains('.') {
                    let clean_lbl = key
                        .strip_prefix("www.")
                        .filter(|r| r.contains('.'))
                        .unwrap_or(&key)
                        .to_string();
                    (key.clone(), clean_lbl)
                } else {
                    continue;
                };
            // State, then queue: the order `queue_reverse` explains.
            let Ok(mut queue) = self.shared.queue.lock() else {
                break;
            };
            if queue.len() >= MAX_DNS_QUEUE
                || !st.forward_by_key.insert(
                    key.clone(),
                    ForwardEntry::Pending,
                    ForwardEntry::is_resolved,
                )
            {
                break;
            }
            queue.push_back(DnsTask::Forward { key, domain, label });
            queued = true;
        }
        drop(st);
        if queued {
            self.shared.cv.notify_one();
        }
    }

    /// Formats a non-blocking human-readable remote host label for `(ip, scope_iface, port)`.
    /// Never blocks on network or `mDNSResponder` I/O.
    pub fn resolve_label(&self, ip: IpAddr, scope_iface: &str, port: u16) -> String {
        self.resolve_label_for_domains(ip, scope_iface, port, &[])
    }

    /// Formats a non-blocking remote host label, checking process-scoped `argv` domain hints
    /// first so exact domains (`api2.cursor.sh`, `api.fireflies.ai`) win over generic CDN
    /// anycast / EC2 PTRs without leaking across unrelated processes on shared CDN IPs.
    pub fn resolve_label_for_domains(
        &self,
        ip: IpAddr,
        scope_iface: &str,
        port: u16,
        proc_domains: &[String],
    ) -> String {
        if let Some(special) = special_addr_label(ip, scope_iface, port) {
            return special;
        }

        let resolved = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());

            // 1. Process-scoped `argv` forward-resolved domain match (`api2.cursor.sh`, SSH alias, etc.)
            let mut proc_match: Option<String> = None;
            for dom in proc_domains {
                let key = dom.to_ascii_lowercase();
                if let Some(ForwardEntry::Resolved { label, ips }) = st.forward_by_key.get(&key) {
                    if ips.contains(&ip) {
                        proc_match = Some(label.clone());
                        break;
                    }
                }
            }

            if let Some(m) = proc_match {
                Some(m)
            } else if let Some(local_hint) = st.local_hints_by_ip.get(&ip) {
                // 2. Machine-local `/etc/hosts` or `~/.ssh/config` static IP mapping
                Some(local_hint.clone())
            } else {
                // 3. Reverse DNS / Bonjour `.local` cache + well-known ASN CIDR table
                match st.cache.get(&ip).cloned() {
                    Some(DnsEntry::Resolved(Some(host))) => Some(host),
                    Some(DnsEntry::Resolved(None)) | Some(DnsEntry::Pending) => {
                        well_known_ip_domain(ip).map(str::to_string)
                    }
                    None => {
                        // No lookup for what the offline table names, nor
                        // for private addresses (`wants_reverse_lookup`).
                        if self.spawn_worker && wants_reverse_lookup(ip) {
                            self.queue_reverse(&mut st, ip);
                        }
                        well_known_ip_domain(ip).map(str::to_string)
                    }
                }
            }
        };

        match resolved.as_deref().filter(|h| !h.is_empty()) {
            Some(host) => format_endpoint_host(Some(host), ip, port),
            None => lan_or_vpn_fallback_label(ip, port).unwrap_or_else(|| {
                if self.name_by_address {
                    address_label(ip, port)
                } else {
                    OTHER_HOSTS_LABEL.into()
                }
            }),
        }
    }
}

/// A remote address shown as itself, with its port under the rules host
/// names follow ([`format_endpoint_host`]): `93.184.216.34`,
/// `93.184.216.34:22`, `[2606:2800:220:1::1]:22`.
fn address_label(ip: IpAddr, port: u16) -> String {
    let keeps_port = !(port == 0 || port == 443 || port >= 49_152);
    match ip {
        IpAddr::V6(v6) if keeps_port => format!("[{v6}]:{port}"),
        _ => format_endpoint_host(Some(&ip.to_string()), ip, port),
    }
}

fn forward_dns_lookup(domain: &str) -> Vec<IpAddr> {
    let Ok(iter) = (domain, 0u16).to_socket_addrs() else {
        return Vec::new();
    };
    let mut ips = Vec::new();
    for sa in iter {
        let ip = match sa.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            v4 => v4,
        };
        if !ip.is_loopback() && !ip.is_unspecified() && !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips
}

fn ssh_display_label(alias: &str, hostname: &str) -> String {
    if hostname.parse::<IpAddr>().is_ok() {
        return alias.to_string();
    }
    if let Some(norm) = normalize_ptr_hostname(hostname) {
        if norm != hostname
            && matches!(
                norm.as_str(),
                "amazonaws.com"
                    | "googleusercontent.com"
                    | "cloudfront.net"
                    | "akamai.net"
                    | "azure.com"
            )
        {
            return alias.to_string();
        }
    }
    hostname.to_string()
}

fn seed_local_host_configs(shared: &Arc<DnsShared>) {
    let mut ip_hints: Vec<(IpAddr, String)> = Vec::new();
    let mut lazy_ssh: Vec<(String, String, String)> = Vec::new();

    if let Ok(hosts_txt) = std::fs::read_to_string("/etc/hosts") {
        ip_hints.extend(parse_etc_hosts(&hosts_txt));
    }

    if let Ok(home) = std::env::var("HOME") {
        let ssh_path = std::path::Path::new(&home).join(".ssh/config");
        if let Ok(ssh_txt) = std::fs::read_to_string(ssh_path) {
            for entry in parse_ssh_config(&ssh_txt) {
                let label = ssh_display_label(&entry.alias, &entry.hostname);
                if let Ok(ip) = entry.hostname.parse::<IpAddr>() {
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        ip_hints.push((ip, label));
                    }
                } else {
                    lazy_ssh.push((entry.alias, label, entry.hostname));
                }
            }
        }
    }

    let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    for (ip, name) in ip_hints {
        st.local_hints_by_ip.entry(ip).or_insert(name);
    }
    for (alias, label, target_domain) in lazy_ssh {
        st.lazy_ssh_by_alias
            .entry(alias)
            .or_insert((label, target_domain));
    }
}

fn dns_worker_loop(shared: Arc<DnsShared>) {
    loop {
        let task = {
            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            while q.is_empty() {
                q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            q.pop_front()
        };
        let Some(task) = task else {
            continue;
        };
        match task {
            DnsTask::SeedLocalConfigs => {
                seed_local_host_configs(&shared);
            }
            DnsTask::Reverse(ip) => {
                let resolved = reverse_dns_lookup(ip).and_then(|raw| normalize_ptr_hostname(&raw));
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.cache
                    .insert(ip, DnsEntry::Resolved(resolved), DnsEntry::is_resolved);
            }
            DnsTask::Forward { key, domain, label } => {
                let ips = forward_dns_lookup(&domain);
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.forward_by_key.insert(
                    key,
                    ForwardEntry::Resolved {
                        label: label.clone(),
                        ips: ips.clone(),
                    },
                    ForwardEntry::is_resolved,
                );
                if domain != label && !st.forward_by_key.contains_key(&domain) {
                    st.forward_by_key.insert(
                        domain,
                        ForwardEntry::Resolved { label, ips },
                        ForwardEntry::is_resolved,
                    );
                }
            }
        }
    }
}

/// Performs a single `getnameinfo(..., NI_NAMEREQD)` reverse lookup via the OS resolver
/// (`mDNSResponder`, covering both unicast DNS PTR and Bonjour `.local` mDNS).
pub fn reverse_dns_lookup(ip: IpAddr) -> Option<String> {
    let mut host_buf = [0 as libc::c_char; 256];
    let rc = match ip {
        IpAddr::V4(v4) => {
            // SAFETY: `sockaddr_in` is a plain C struct of integers; all
            // zeros is a valid value of it.
            let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sa.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_addr.s_addr = u32::from_ne_bytes(v4.octets());
            // SAFETY: `sa` is a complete `sockaddr_in` and its size is
            // passed; `host_buf` is writable for the length passed, and no
            // service buffer is asked for (null, 0).
            unsafe {
                libc::getnameinfo(
                    (&raw const sa).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                    host_buf.as_mut_ptr(),
                    host_buf.len() as libc::socklen_t,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
        }
        IpAddr::V6(v6) => {
            // SAFETY: as for `sockaddr_in` above.
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sa.sin6_len = std::mem::size_of::<libc::sockaddr_in6>() as u8;
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_addr.s6_addr = v6.octets();
            // SAFETY: as for the IPv4 call, with a complete `sockaddr_in6`.
            unsafe {
                libc::getnameinfo(
                    (&raw const sa).cast(),
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                    host_buf.as_mut_ptr(),
                    host_buf.len() as libc::socklen_t,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
        }
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: on success `getnameinfo` has written a NUL-terminated name
    // into `host_buf` (which was zero-initialised as well).
    let raw = unsafe { std::ffi::CStr::from_ptr(host_buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    (!raw.is_empty()).then_some(raw)
}

fn special_addr_label(ip: IpAddr, scope_iface: &str, port: u16) -> Option<String> {
    if ip.is_loopback() {
        return Some(if port > 0 && port < 49_152 {
            format!("localhost:{port}")
        } else {
            "localhost".to_string()
        });
    }
    if ip.is_multicast() {
        return Some("multicast".to_string());
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4 == Ipv4Addr::BROADCAST {
                return Some("broadcast".to_string());
            }
            if v4.is_link_local() {
                return Some("link-local".to_string());
            }
        }
        IpAddr::V6(v6) => {
            if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                let sc = scope_iface
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect::<String>();
                return Some(match sc.as_str() {
                    "awdl0" => "awdl0 (AirDrop)".to_string(),
                    "llw0" => "llw0 (Peer)".to_string(),
                    s if s.starts_with("utun") => format!("{s} (Tunnel)"),
                    "" => "link-local".to_string(),
                    s => format!("fe80::…%{s}"),
                });
            }
        }
    }
    None
}

/// Formats private RFC 1918 / Unique-Local LAN peers and Tailscale / CGNAT peers
/// cleanly when they have no PTR or mDNS hostname, instead of mixing local LAN
/// traffic into `Other Hosts`.
pub fn lan_or_vpn_fallback_label(ip: IpAddr, port: u16) -> Option<String> {
    let keep_port = port > 0 && port != 443 && port < 49_152;
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_private() {
                return Some(if keep_port {
                    format!("{v4}:{port} (LAN)")
                } else {
                    format!("{v4} (LAN)")
                });
            }
            // RFC 6598 Shared / Tailscale / WireGuard CGNAT: 100.64.0.0/10
            if o[0] == 100 && (64..=127).contains(&o[1]) {
                return Some(if keep_port {
                    format!("{v4}:{port} (Tailscale/VPN)")
                } else {
                    format!("{v4} (Tailscale/VPN)")
                });
            }
            None
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // Tailscale IPv6 ULA: fd7a:115c:a1e0::/48
            if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
                return Some(if keep_port {
                    format!("Tailscale:{port}")
                } else {
                    "Tailscale".to_string()
                });
            }
            // RFC 4193 Unique Local IPv6: fc00::/7
            if (s[0] & 0xfe00) == 0xfc00 {
                return Some(if keep_port {
                    format!("[{v6}]:{port} (LAN)")
                } else {
                    format!("{v6} (LAN)")
                });
            }
            None
        }
    }
}

/// Formats a resolved domain or unresolved `ip:port` into a compact endpoint label.
pub fn format_endpoint_host(resolved: Option<&str>, ip: IpAddr, port: u16) -> String {
    if let Some(host) = resolved.filter(|h| !h.is_empty()) {
        // Omit noisy `:443` (default TLS/QUIC) and ephemeral LAN peer ports (`>= 49152`),
        // while keeping informative non-443 service ports (`:53`, `:80`, `:22`, `:993`, `:5223`).
        if port == 0 || port == 443 || port >= 49_152 {
            host.to_string()
        } else {
            format!("{host}:{port}")
        }
    } else {
        match ip {
            IpAddr::V4(v4) => {
                if port > 0 {
                    format!("{v4}:{port}")
                } else {
                    v4.to_string()
                }
            }
            IpAddr::V6(v6) => {
                if port > 0 {
                    format!("[{v6}]:{port}")
                } else {
                    v6.to_string()
                }
            }
        }
    }
}

fn is_noisy_ptr_label(lbl: &str) -> bool {
    if lbl.is_empty() {
        return true;
    }
    if lbl.bytes().all(|b| b.is_ascii_digit()) || lbl.contains("---") {
        return true;
    }
    let digits = lbl.bytes().filter(|b| b.is_ascii_digit()).count();
    let hyphens = lbl.bytes().filter(|&b| b == b'-').count();
    if digits >= 4 || (hyphens >= 2 && digits >= 2) {
        return true;
    }
    digits >= 1
        && [
            "ec2-", "cdn-", "lb-", "ip-", "dyn-", "pool-", "static-", "host-", "edge-", "pop-",
            "srv-", "server-",
        ]
        .iter()
        .any(|pfx| lbl.starts_with(pfx))
}

/// Cleans reverse-DNS PTR names by collapsing noisy edge/IP-encoded subdomains
/// while preserving clean domains (`1e100.net`, `github.com`, `amazonaws.com`,
/// `dns.google`, `one.one.one.one`, `macbook.local`).
pub fn normalize_ptr_hostname(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean.is_empty()
        || clean == "localhost"
        || clean.ends_with(".in-addr.arpa")
        || clean.ends_with(".ip6.arpa")
        || clean.parse::<IpAddr>().is_ok()
    {
        return (clean == "localhost").then(|| "localhost".to_string());
    }

    if clean.ends_with(".local")
        || clean.ends_with(".localdomain")
        || clean.ends_with(".home.arpa")
        || clean.ends_with(".lan")
        || clean.ends_with(".home")
        || clean.ends_with(".internal")
        || clean.ends_with(".ts.net")
        || !clean.contains('.')
    {
        return Some(clean);
    }

    // Canonical cloud/CDN suffixes where edge PTRs encode random POP/router IDs.
    for &(suffix, canonical) in &[
        (".1e100.net", "1e100.net"),
        (".googleusercontent.com", "googleusercontent.com"),
        (".googlevideo.com", "googlevideo.com"),
        (".cloudfront.net", "cloudfront.net"),
        (".awsglobalaccelerator.com", "amazonaws.com"),
        (".akamaitechnologies.com", "akamaitechnologies.com"),
        (".akamaiedge.net", "akamai.net"),
        (".akamaihd.net", "akamai.net"),
        (".akaquill.net", "akamai.net"),
        (".edgekey.net", "akamai.net"),
        (".edgesuite.net", "akamai.net"),
        (".akamai.net", "akamai.net"),
        (".fastly.net", "fastly.net"),
        (".cloudflare.com", "cloudflare.com"),
        (".fbcdn.net", "fbcdn.net"),
        (".whatsapp.net", "whatsapp.net"),
        (".aaplimg.com", "aaplimg.com"),
        (".icloud-content.com", "icloud.com"),
        (".azureedge.net", "azure.com"),
        (".trafficmanager.net", "azure.com"),
        (".cloudapp.azure.com", "azure.com"),
        (".adguard-dns.com", "adguard-dns.com"),
    ] {
        if clean == canonical || clean.ends_with(suffix) {
            return Some(canonical.to_string());
        }
    }
    if clean.ends_with(".amazonaws.com") {
        if clean == "s3.amazonaws.com" || clean.starts_with("s3.") {
            return Some("s3.amazonaws.com".to_string());
        }
        return Some("amazonaws.com".to_string());
    }

    let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 2 {
        return Some(parts.join("."));
    }
    let two_part_tld = parts.len() >= 3
        && parts[parts.len() - 1].len() == 2
        && matches!(
            parts[parts.len() - 2],
            "co" | "com" | "org" | "net" | "gov" | "edu" | "ac"
        );
    let min_keep = if two_part_tld { 3 } else { 2 };
    let mut start = 0usize;
    while parts.len() - start > min_keep && is_noisy_ptr_label(parts[start]) {
        start += 1;
    }
    Some(parts[start..].join("."))
}

/// Well-known single-owner anycast, cloud, CDN, DNS, AI, and messenger CIDR blocks
/// that commonly omit PTR records. Used when reverse DNS has no PTR record (or while
/// lookup is still in flight).
pub fn well_known_ip_domain(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let u = u32::from_be_bytes(o);
            match o {
                // Public DNS resolvers
                [1, 1, 1, 1] | [1, 0, 0, 1] => Some("cloudflare.com"),
                [8, 8, 8, 8] | [8, 8, 4, 4] => Some("dns.google"),
                [9, 9, 9, 9] | [149, 112, 112, 112] => Some("quad9.net"),
                [94, 140, 14 | 15, _] => Some("adguard-dns.com"),
                [45, 90, 28 | 29, _] => Some("nextdns.io"),
                [208, 67, 220 | 222, _] => Some("opendns.com"),

                // Apple owns the entire 17.0.0.0/8 block
                [17, _, _, _] => Some("apple.com"),

                // OpenAI dedicated blocks (check before generic Azure/Akamai)
                _ if (u & 0xffff_fff0) == 0x1762_8eb0
                    || (u & 0xffff_fff0) == 0x2854_b4e0
                    || (u & 0xffff_fff0) == 0x0d42_0b60 =>
                {
                    Some("openai.com")
                }

                // Anthropic: 160.79.104.0/23
                [160, 79, 104 | 105, _] => Some("anthropic.com"),

                // Notion: 208.103.161.0/24
                [208, 103, 161, _] => Some("notion.so"),

                // GitHub: 140.82.112.0/20, 185.199.108.0/22, 192.30.252.0/22 + Actions/Git edge /24s
                _ if (u & 0xffff_f000) == 0x8c52_7000
                    || (u & 0xffff_fc00) == 0xb9c7_6c00
                    || (u & 0xffff_fc00) == 0xc01e_fc00 =>
                {
                    Some("github.com")
                }
                [20, 200, 245, _]
                | [20, 201, 28, _]
                | [20, 205, 243, _]
                | [20, 27, 177, _]
                | [20, 87, 245, _]
                | [4, 237, 22, _] => Some("github.com"),

                // Cloudflare anycast: 104.16.0.0/12, 172.64.0.0/13, 162.158.0.0/15,
                // 108.162.192.0/18, 198.41.128.0/17, 188.114.96.0/20, 190.93.240.0/20, 141.101.64.0/18
                [104, b, _, _] if (16..=31).contains(&b) => Some("cloudflare.com"),
                [172, b, _, _] if (64..=71).contains(&b) => Some("cloudflare.com"),
                [162, 158 | 159, _, _] => Some("cloudflare.com"),
                [108, 162, c, _] if c >= 192 => Some("cloudflare.com"),
                [198, 41, c, _] if c >= 128 => Some("cloudflare.com"),
                [188, 114, c, _] if (96..=111).contains(&c) => Some("cloudflare.com"),
                [190, 93, c, _] if c >= 240 => Some("cloudflare.com"),
                [141, 101, c, _] if (64..=127).contains(&c) => Some("cloudflare.com"),
                [103, 21, c, _] if (244..=247).contains(&c) => Some("cloudflare.com"),

                // Fastly anycast: 151.101.0.0/16, 199.232.0.0/16
                [151, 101, _, _] | [199, 232, _, _] => Some("fastly.net"),

                // Akamai CDN & Private Relay egress: 172.224.0.0/12, 104.64.0.0/10, 184.24.0.0/13,
                // 184.50.0.0/15, 184.84.0.0/14, 23.0.0.0/12, 23.32.0.0/11, 23.64.0.0/14, 23.192.0.0/11, 2.16.0.0/13
                [172, b, _, _] if (224..=239).contains(&b) => Some("akamai.net"),
                [104, b, _, _] if (64..=127).contains(&b) => Some("akamai.net"),
                [184, b, _, _] if (24..=31).contains(&b) || (84..=87).contains(&b) => {
                    Some("akamai.net")
                }
                [184, 50 | 51, _, _] | [95, 100 | 101, _, _] | [96, 6 | 7, _, _] => {
                    Some("akamai.net")
                }
                [23, b, _, _] if b <= 15 || (32..=67).contains(&b) || (192..=223).contains(&b) => {
                    Some("akamai.net")
                }
                [2, b, _, _] if (16..=23).contains(&b) => Some("akamai.net"),

                // Google (1e100.net) & Google Cloud (googleusercontent.com)
                [142, 250 | 251, _, _] | [172, 217 | 253, _, _] | [74, 125, _, _] => {
                    Some("1e100.net")
                }
                [216, 58, c, _] if c >= 192 => Some("1e100.net"),
                [216, 239, c, _] if (32..=63).contains(&c) => Some("1e100.net"),
                [64, 233, c, _] if (160..=191).contains(&c) => Some("1e100.net"),
                [66, 102, c, _] if c <= 15 => Some("1e100.net"),
                [66, 249, c, _] if (64..=95).contains(&c) => Some("1e100.net"),
                [72, 14, c, _] if c >= 192 => Some("1e100.net"),
                [108, 177, c, _] if c <= 127 => Some("1e100.net"),
                [209, 85, c, _] if c >= 128 => Some("1e100.net"),
                [34, b, _, _] if (64..=191).contains(&b) => Some("googleusercontent.com"),
                [35, b, _, _] if (184..=247).contains(&b) => Some("googleusercontent.com"),

                // AWS CloudFront
                [13, 32 | 33 | 35, _, _]
                | [54, 192, _, _]
                | [99, 84 | 86, _, _]
                | [108, 138 | 139, _, _]
                | [143, 204, _, _] => Some("cloudfront.net"),
                [13, b, _, _] if (224..=227).contains(&b) => Some("cloudfront.net"),
                [108, b, _, _] if (156..=159).contains(&b) => Some("cloudfront.net"),
                [205, 251, c, _] if c >= 192 => Some("cloudfront.net"),

                // AWS Global Accelerator & EC2
                [75, 2, _, _] => Some("amazonaws.com"),
                [99, 83, c, _] if c >= 128 => Some("amazonaws.com"),
                [15, 197, c, _] | [3, 33, c, _] if c >= 128 => Some("amazonaws.com"),
                [3, b, _, _] if b <= 143 || (208..=239).contains(&b) => Some("amazonaws.com"),
                [16, b, _, _] if (16..=31).contains(&b) || (112..=115).contains(&b) => {
                    Some("amazonaws.com")
                }
                [18, b, _, _] if b >= 128 => Some("amazonaws.com"),
                [34, b, _, _] if b >= 192 => Some("amazonaws.com"),
                [35, b, _, _] if (152..=183).contains(&b) => Some("amazonaws.com"),
                [44, b, _, _] if b >= 192 => Some("amazonaws.com"),
                [52, b, _, _] if b <= 95 || (192..=223).contains(&b) => Some("amazonaws.com"),
                [54, b, _, _] if b >= 64 => Some("amazonaws.com"),
                [63, b, _, _] if (176..=183).contains(&b) => Some("amazonaws.com"),

                // Microsoft / Azure
                [13, b, _, _] if (64..=107).contains(&b) => Some("microsoft.com"),
                [20, b, _, _] if (36..=128).contains(&b) => Some("microsoft.com"),
                [40, b, _, _] if (64..=127).contains(&b) => Some("microsoft.com"),
                [52, b, _, _] if (96..=115).contains(&b) => Some("microsoft.com"),

                // Meta / WhatsApp / Instagram
                [157, 240, _, _] => Some("fbcdn.net"),
                [31, 13, c, _] if (24..=31).contains(&c) || (64..=127).contains(&c) => {
                    Some("fbcdn.net")
                }
                [66, 220, c, _] if (144..=159).contains(&c) => Some("fbcdn.net"),
                [69, 63, c, _] if (176..=191).contains(&c) => Some("fbcdn.net"),
                [69, 171, c, _] if c >= 224 => Some("fbcdn.net"),
                [173, 252, c, _] if (64..=127).contains(&c) => Some("fbcdn.net"),
                [179, 60, c, _] if (192..=195).contains(&c) => Some("fbcdn.net"),
                [185, 60, c, _] if (216..=219).contains(&c) => Some("fbcdn.net"),

                // Telegram: 149.154.160.0/20, 91.108.{4,8,12,16,20,56}.0/22, 95.161.64.0/20
                _ if (u & 0xffff_f000) == 0x959a_a000
                    || (u & 0xffff_fc00) == 0x5b6c_0400
                    || (u & 0xffff_fc00) == 0x5b6c_0800
                    || (u & 0xffff_fc00) == 0x5b6c_0c00
                    || (u & 0xffff_fc00) == 0x5b6c_1000
                    || (u & 0xffff_fc00) == 0x5b6c_1400
                    || (u & 0xffff_fc00) == 0x5b6c_3800
                    || (u & 0xffff_f000) == 0x5fa1_4000 =>
                {
                    Some("telegram.org")
                }

                // Vercel & Fly.io
                [76, 76, 21, _] => Some("vercel.com"),
                [66, 241, 124 | 125, _] => Some("fly.io"),

                _ => None,
            }
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            match (s[0], s[1]) {
                // Cloudflare
                (0x2606, 0x4700) | (0x2803, 0xf800) | (0x2405, 0xb500) | (0x2c0f, 0xf248) => {
                    Some("cloudflare.com")
                }
                (0x2a06, b) if (b & 0xfff8) == 0x98c0 => Some("cloudflare.com"),
                // Google DNS & Google 1e100 / GCP
                (0x2001, 0x4860) if s[2] == 0x4860 && (s[7] == 0x8888 || s[7] == 0x8844) => {
                    Some("dns.google")
                }
                (0x2001, 0x4860)
                | (0x2607, 0xf8b0)
                | (0x2800, 0x03f0)
                | (0x2a00, 0x1450)
                | (0x2c0f, 0xfb50) => Some("1e100.net"),
                (0x2600, b) if (b & 0xfff0) == 0x1900 => Some("googleusercontent.com"),
                // Apple
                (0x2620, 0x0149) | (0x2a01, 0xb740) => Some("apple.com"),
                // Fastly
                (0x2a04, 0x4e40) => Some("fastly.net"),
                // Akamai
                (0x2600, b) if (b & 0xff00) == 0x1400 => Some("akamai.net"),
                // AWS CloudFront & EC2
                (0x2600, b) if (b & 0xfff0) == 0x9000 => Some("cloudfront.net"),
                (0x2600, b) if (b & 0xff00) == 0x1f00 => Some("amazonaws.com"),
                // Microsoft / Azure
                (0x2603, b) if (b & 0xff00) == 0x1000 => Some("microsoft.com"),
                (0x2620, 0x01ec) => Some("microsoft.com"),
                // Meta
                (0x2a03, 0x2880) => Some("fbcdn.net"),
                // Anthropic
                (0x2607, 0x6bc0) => Some("anthropic.com"),
                // AdGuard DNS & NextDNS
                (0x2a10, 0x50c0) => Some("adguard-dns.com"),
                (0x2a07, 0xa8c0) => Some("nextdns.io"),
                // Telegram
                (0x2001, 0x0b28) if s[2] == 0xf23d || s[2] == 0xf23f => Some("telegram.org"),
                (0x2001, 0x067c) if s[2] == 0x04e8 => Some("telegram.org"),
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Snapshot from (interface, bytes_in, bytes_out, packets_in, packets_out).
    fn snapshot(ifaces: &[(&str, u32, u32, u32, u32)]) -> NetCounters {
        ifaces
            .iter()
            .map(|&(name, bytes_in, bytes_out, packets_in, packets_out)| {
                let counters = IfCounters {
                    bytes_in,
                    bytes_out,
                    packets_in,
                    packets_out,
                };
                (name.to_string(), counters)
            })
            .collect()
    }

    #[test]
    fn compute_net_rates_aggregates_interfaces() {
        let prev = snapshot(&[("en0", 100, 200, 1, 2), ("en1", 50, 100, 1, 1)]);
        let cur = snapshot(&[("en0", 300, 500, 3, 5), ("en1", 100, 160, 2, 2)]);
        let rates = compute_net_rates(&prev, &cur, 2.0);
        assert_eq!(rates.bytes_in_per_sec, 125.0);
        assert_eq!(rates.bytes_out_per_sec, 180.0);
    }

    #[test]
    fn compute_net_rates_iface_filters_target_only() {
        let prev = snapshot(&[("en0", 100, 200, 1, 2), ("en1", 10, 20, 1, 1)]);
        let cur = snapshot(&[("en0", 160, 260, 2, 3), ("en1", 110, 220, 2, 3)]);
        let rates = compute_net_rates_iface(&prev, &cur, 2.0, "en0");
        assert_eq!(rates.bytes_in_per_sec, 30.0);
        assert_eq!(rates.bytes_out_per_sec, 30.0);
    }

    #[test]
    fn compute_net_rates_counts_across_32bit_wrap() {
        // en0's byte counters wrap in both directions between the two samples
        // while its packet counters keep rising; en1 does not wrap.
        let prev = snapshot(&[
            ("en0", u32::MAX - 999, u32::MAX - 1_999, 7_000, 9_000),
            ("en1", 10, 20, 1, 1),
        ]);
        let cur = snapshot(&[("en0", 1_000, 2_000, 7_002, 9_003), ("en1", 110, 220, 2, 3)]);
        let en0 = compute_net_rates_iface(&prev, &cur, 2.0, "en0");
        assert_eq!(en0.bytes_in_per_sec, 1_000.0);
        assert_eq!(en0.bytes_out_per_sec, 2_000.0);
        let all = compute_net_rates(&prev, &cur, 2.0);
        assert_eq!(all.bytes_in_per_sec, 1_050.0);
        assert_eq!(all.bytes_out_per_sec, 2_100.0);
    }

    #[test]
    fn compute_net_rates_skips_recreated_interface() {
        // utun5 was torn down and came back under the same name, so all its
        // counters restarted from zero. en0 kept running and is still counted.
        let prev = snapshot(&[
            ("utun5", 26_624, 55_296, 178, 274),
            ("en0", 1_000, 2_000, 10, 20),
        ]);
        let cur = snapshot(&[("utun5", 1_024, 2_048, 3, 5), ("en0", 1_500, 2_250, 11, 21)]);
        let utun5 = compute_net_rates_iface(&prev, &cur, 0.25, "utun5");
        assert_eq!(utun5.bytes_in_per_sec, 0.0);
        assert_eq!(utun5.bytes_out_per_sec, 0.0);
        let all = compute_net_rates(&prev, &cur, 0.25);
        assert_eq!(all.bytes_in_per_sec, 2_000.0);
        assert_eq!(all.bytes_out_per_sec, 1_000.0);

        // One packet counter going backwards is enough: here the new tunnel
        // has already sent more than the old one did, but received less.
        let cur = snapshot(&[("utun5", 1_024, 90_112, 3, 300)]);
        let utun5 = compute_net_rates_iface(&prev, &cur, 0.25, "utun5");
        assert_eq!(utun5.bytes_in_per_sec, 0.0);
        assert_eq!(utun5.bytes_out_per_sec, 0.0);
    }

    #[test]
    fn compute_net_rates_total_may_exceed_32_bits() {
        // 3 GB on each of two interfaces: the sum does not fit the counter type.
        let prev = snapshot(&[("en0", 1, 1, 1, 1), ("en1", 1, 1, 1, 1)]);
        let cur = snapshot(&[
            ("en0", 3_000_000_001, 1, 2_000_001, 1),
            ("en1", 3_000_000_001, 1, 2_000_001, 1),
        ]);
        let rates = compute_net_rates(&prev, &cur, 1.0);
        assert_eq!(rates.bytes_in_per_sec, 6_000_000_000.0);
        assert_eq!(rates.bytes_out_per_sec, 0.0);
    }

    #[test]
    fn compute_disk_rates_handles_regular_and_zero_delta() {
        let rates = compute_disk_rates(&(100, 200), &(300, 500), 2.0);
        assert_eq!(rates.read_bytes_per_sec, 100.0);
        assert_eq!(rates.write_bytes_per_sec, 150.0);

        let zero = compute_disk_rates(&(300, 500), &(100, 200), 2.0);
        assert_eq!(zero.read_bytes_per_sec, 0.0);
        assert_eq!(zero.write_bytes_per_sec, 0.0);
    }

    #[test]
    fn parse_nettop_output_parses_processes_ipv4_ipv6_quic_loopback_and_skips_wildcards() {
        let sample = "\
,bytes_in,bytes_out,
apsd.379,3184741,7770640,
tcp4 192.168.0.173:54105<->17.188.185.134:5223,3184741,7770640,
mDNSResponder.475,1440033004,410737118,
udp6 *.5353<->*.*,800464996,183545692,
udp4 *:5353<->*:*,639568008,227191426,
sharingd.730,28764,24460,
quic6 fe80::248a:8aff:fe58:a67a%awdl0.56992<->fe80::48b5:c2ff:fef8:bef6%awdl0.59895,28764,24460,
Cursor Helper (.51873,12944495,894648,
tcp4 127.0.0.1:32538<->*:*,,,
tcp4 192.168.0.173:64674<->185.199.110.133:443,,,
tcp4 127.0.0.1:54407<->127.0.0.1:54390,271,625,
tcp4 192.168.0.173:55591<->52.21.130.202:443,12615059,384491,
tcp4 192.168.0.173:55586<->52.21.130.202:443,92029,60878,
tcp6 2606:4700::1.51200<->2606:4700:3033::ac43:bd8f.443,8192,1024,
udp6 [2606:4700::2]:51201<->[2001:4860:4860::8888]:53,512,256,
";

        let snap = parse_nettop_output(sample).expect("a nettop table");
        assert_eq!(snap.totals.get(&379), Some(&(3_184_741, 7_770_640)));
        assert_eq!(snap.totals.get(&475), Some(&(1_440_033_004, 410_737_118)));
        assert_eq!(snap.totals.get(&730), Some(&(28_764, 24_460)));
        assert_eq!(snap.totals.get(&51873), Some(&(12_944_495, 894_648)));
        // IPv6 `.port` (`59895`) must NEVER be misread as a PID!
        assert!(!snap.totals.contains_key(&59895));

        assert!(
            !snap.sockets.contains_key(&475),
            "wildcard *:* and *.* sockets have no remote host"
        );
        // They are kept apart, with their bytes: mDNSResponder's two
        // sockets hold all of its traffic.
        let unbound = &snap.unbound[&475];
        assert_eq!(unbound.len(), 2);
        assert!(unbound
            .iter()
            .all(|s| s.remote_ip.is_unspecified() && s.remote_port == 0 && s.local_port == 5353));
        assert_eq!(
            unbound.iter().map(|s| s.rx_bytes).sum::<u64>(),
            1_440_033_004
        );
        assert_eq!(unbound.iter().map(|s| s.tx_bytes).sum::<u64>(), 410_737_118);
        // A wildcard row without bytes is no socket worth tracking.
        assert!(!snap.unbound.contains_key(&51873));

        let apsd_socks = &snap.sockets[&379];
        assert_eq!(apsd_socks.len(), 1);
        assert_eq!(
            apsd_socks[0].remote_ip,
            "17.188.185.134".parse::<IpAddr>().unwrap()
        );
        assert_eq!(apsd_socks[0].remote_port, 5223);
        assert_eq!(apsd_socks[0].local_port, 54105);

        let share_socks = &snap.sockets[&730];
        assert_eq!(share_socks.len(), 1);
        assert_eq!(share_socks[0].proto, 3); // quic
        assert_eq!(share_socks[0].scope_iface, "awdl0");
        assert_eq!(share_socks[0].remote_port, 59895);

        let cur_socks = &snap.sockets[&51873];
        // 0-byte idle sockets (`*:*` and `185.199.110.133:443,,,`) are skipped;
        // loopback + 2 distinct local ports to 52.21.130.202 + 2 IPv6 sockets = 5 sockets.
        assert_eq!(cur_socks.len(), 5);
    }

    #[test]
    fn output_that_is_not_a_nettop_table_is_no_snapshot() {
        // A failed run must not look like a machine without traffic.
        assert!(parse_nettop_output("").is_none());
        assert!(parse_nettop_output("nettop: an error message instead of a table\n").is_none());
        assert!(parse_nettop_output("time,bytes_in\n").is_none());
        // The header alone is a table: nothing has any traffic.
        let empty = parse_nettop_output(",bytes_in,bytes_out,\n").expect("a table");
        assert!(empty.totals.is_empty() && empty.sockets.is_empty() && empty.unbound.is_empty());
    }

    #[test]
    fn ptr_normalization_and_well_known_domains_clean_noisy_cloud_hosts() {
        assert_eq!(
            normalize_ptr_hostname("ec2-52-21-130-202.compute-1.amazonaws.com."),
            Some("amazonaws.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("ec2-63-181-192-238.eu-central-1.compute.amazonaws.com"),
            Some("amazonaws.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("s3.us-east-1.amazonaws.com"),
            Some("s3.amazonaws.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("cdn-185-199-110-133.github.com"),
            Some("github.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("lb-140-82-114-25-iad.github.com"),
            Some("github.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("lcmcta-ae-in-f10.1e100.net"),
            Some("1e100.net".into())
        );
        assert_eq!(
            normalize_ptr_hostname("1.80.190.35.bc.googleusercontent.com"),
            Some("googleusercontent.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("dns.google"),
            Some("dns.google".into())
        );
        assert_eq!(
            normalize_ptr_hostname("one.one.one.one"),
            Some("one.one.one.one".into())
        );
        assert_eq!(
            normalize_ptr_hostname("api.openai.com"),
            Some("api.openai.com".into())
        );
        assert_eq!(
            normalize_ptr_hostname("macbook-pro.local"),
            Some("macbook-pro.local".into())
        );

        let resolver = DnsResolver::with_entries([
            (
                "52.21.130.202".parse().unwrap(),
                Some("ec2-52-21-130-202.compute-1.amazonaws.com".into()),
            ),
            ("198.51.100.42".parse().unwrap(), None),
        ]);
        assert_eq!(
            resolver.resolve_label("52.21.130.202".parse().unwrap(), "", 443),
            "amazonaws.com"
        );
        assert_eq!(
            resolver.resolve_label("17.188.185.134".parse().unwrap(), "", 5223),
            "apple.com:5223"
        );
        assert_eq!(
            resolver.resolve_label("104.18.18.125".parse().unwrap(), "", 443),
            "cloudflare.com"
        );
        assert_eq!(
            resolver.resolve_label("127.0.0.1".parse().unwrap(), "", 11434),
            "localhost:11434"
        );
        assert_eq!(
            resolver.resolve_label("127.0.0.1".parse().unwrap(), "", 54390),
            "localhost"
        );
        assert_eq!(
            resolver.resolve_label("fe80::48b5:c2ff:fef8:bef6".parse().unwrap(), "awdl0", 59895),
            "awdl0 (AirDrop)"
        );
        assert_eq!(
            resolver.resolve_label("198.51.100.42".parse().unwrap(), "", 8443),
            OTHER_HOSTS_LABEL
        );
        assert_eq!(
            format_endpoint_host(None, "198.51.100.42".parse().unwrap(), 8443),
            "198.51.100.42:8443"
        );
    }

    #[test]
    fn disallowed_file_tlds_table_is_strictly_sorted() {
        for pair in DISALLOWED_FILE_TLDS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "DISALLOWED_FILE_TLDS out of sorted order: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn extract_host_hints_from_args_finds_urls_ssh_and_rejects_scripts_and_mach_services() {
        let mcp_args = vec![
            "node".into(),
            "/Users/me/.npm/mcp-remote/dist/index.js".into(),
            "https://api.fireflies.ai/mcp".into(),
        ];
        assert_eq!(
            extract_host_hints_from_args("node", &mcp_args),
            vec!["api.fireflies.ai"]
        );

        let agent_args = vec![
            "cursor-agent".into(),
            "--endpoint=https://api2.cursor.sh:443/v1".into(),
            "--utility-sub-type=network.mojom.NetworkService".into(),
            "setup.sh".into(),
            "Cargo.toml".into(),
        ];
        assert_eq!(
            extract_host_hints_from_args("cursor-agent", &agent_args),
            vec!["api2.cursor.sh"]
        );

        let git_args = vec![
            "git".into(),
            "fetch".into(),
            "git@github.com:k06a/macpow.git".into(),
        ];
        assert_eq!(
            extract_host_hints_from_args("git", &git_args),
            vec!["github.com"]
        );

        let ssh_args = vec![
            "ssh".into(),
            "-p".into(),
            "22".into(),
            "prod-hetzner".into(),
        ];
        assert_eq!(
            extract_host_hints_from_args("ssh", &ssh_args),
            vec!["prod-hetzner"]
        );

        let npm_args = vec!["node".into(), "@solana/kit/index.mjs".into()];
        assert!(extract_host_hints_from_args("node", &npm_args).is_empty());
    }

    /// The hints of a command line given as one string of words.
    fn hints(command_line: &str) -> Vec<String> {
        let args: Vec<String> = command_line.split(' ').map(String::from).collect();
        extract_host_hints_from_args(&args[0], &args)
    }

    #[test]
    fn ssh_family_hints_come_from_the_host_position_only() {
        // Every hint is looked up through DNS, so a file name, a key file or
        // a remote command must never become one.
        assert_eq!(hints("scp backup.zip host:"), ["host"]);
        assert_eq!(
            hints("scp notes.md deploy@files.example.com:/srv/"),
            ["files.example.com"]
        );
        assert_eq!(hints("scp -P 2222 -i id.pem a.log b.log box:logs"), ["box"]);
        assert_eq!(hints("scp ./dir/a:b.txt backup.zip"), [] as [&str; 0]);
        assert_eq!(hints("ssh -i deploy.pem prod"), ["prod"]);
        assert_eq!(hints("ssh host tail -f app.log"), ["host"]);
        assert_eq!(
            hints("ssh -vp 22 me@example.org cat notes.md"),
            ["example.org"]
        );
        assert_eq!(
            hints("ssh -p22 -oStrictHostKeyChecking=no build.example.net"),
            ["build.example.net"]
        );
        assert_eq!(hints("ssh -o ProxyJump=jump.zip target"), ["target"]);
        assert_eq!(
            hints("sftp -i key.pem files.example.org:/pub readme.txt"),
            ["files.example.org"]
        );
        assert_eq!(
            hints("autossh -M 0 -N tunnel.example.io"),
            ["tunnel.example.io"]
        );
        // An ssh URL is still read by the scheme scan.
        assert_eq!(
            hints("ssh ssh://git@code.example.dev:2222/repo"),
            ["code.example.dev"]
        );
    }

    #[test]
    fn other_network_tools_do_not_hint_file_names() {
        assert_eq!(
            hints("curl -o clip.mov --cacert ca.pem --key client.key https://example.com/x"),
            ["example.com"]
        );
        assert_eq!(
            hints("wget -O image.iso mirror.example.org"),
            ["mirror.example.org"]
        );
        assert_eq!(hints("ping example.net"), ["example.net"]);
    }

    #[test]
    fn file_extension_list_is_sorted_for_binary_search() {
        assert!(
            DISALLOWED_FILE_TLDS
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "binary_search needs a sorted list without duplicates"
        );
    }

    #[test]
    fn reverse_lookups_are_not_sent_for_private_or_nameless_addresses() {
        for ip in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.169",
            "100.64.0.1",
            "100.127.255.254",
            "169.254.10.20",
            "255.255.255.255",
            "127.0.0.1",
            "0.0.0.0",
            "224.0.0.251",
            "fe80::1",
            "fd7a:115c:a1e0::1234",
            "fc00::1",
            "::1",
            "ff02::fb",
            // Named by the built-in table: no lookup needed.
            "17.188.185.134",
        ] {
            assert!(!wants_reverse_lookup(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "95.216.10.20",
            // Next to the private ranges, but public.
            "172.15.255.255",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "192.169.0.1",
            "2a01:4f9::1",
        ] {
            assert!(wants_reverse_lookup(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn lru_map_drops_the_entries_used_longest_ago() {
        let mut map: LruMap<u32, &str> = LruMap::new(8);
        for key in 0..8 {
            assert!(map.insert(key, "kept", |_| true));
        }
        // Using 0 makes 1 the oldest entry.
        assert_eq!(map.get(&0), Some(&"kept"));
        assert!(map.insert(8, "new", |_| true));
        assert!(!map.contains_key(&1), "one eighth of 8: the oldest goes");
        assert!((2..=8).chain([0]).all(|key| map.contains_key(&key)));
        // Replacing an existing key needs no room.
        assert!(map.insert(8, "again", |_| false));
        assert_eq!(map.entries.len(), 8);
        // Nothing may go: the new key is refused and the map is unchanged.
        assert!(!map.insert(9, "refused", |_| false));
        assert!(!map.contains_key(&9) && map.entries.len() == 8);
    }

    /// Addresses a reverse lookup is sent for, all different.
    fn public_ip(n: u32) -> IpAddr {
        IpAddr::V4(Ipv4Addr::from(0x5fd8_0000 + n)) // 95.216.0.0 + n
    }

    #[test]
    fn an_address_is_marked_pending_only_with_its_lookup_in_the_queue() {
        // No worker takes anything from this resolver's queue.
        let resolver = DnsResolver::with_queue([]);
        let queue_len = || resolver.shared.queue.lock().unwrap().len();
        let is_cached = |ip: IpAddr| {
            resolver
                .shared
                .state
                .lock()
                .unwrap()
                .cache
                .contains_key(&ip)
        };

        for n in 0..MAX_DNS_QUEUE as u32 {
            resolver.warm_ip(public_ip(n));
        }
        assert_eq!(queue_len(), MAX_DNS_QUEUE);
        resolver.warm_ip(public_ip(0));
        assert_eq!(queue_len(), MAX_DNS_QUEUE, "pending: not queued twice");

        // The queue is full: the next address is neither queued nor marked,
        // by either of the two ways a lookup is requested.
        let late = public_ip(100_000);
        resolver.warm_ip(late);
        assert_eq!(resolver.resolve_label(late, "", 443), OTHER_HOSTS_LABEL);
        assert_eq!(queue_len(), MAX_DNS_QUEUE);
        assert!(
            !is_cached(late),
            "marked pending without a lookup on its way"
        );
        resolver.hint_domains(&["late.example.com".into()]);
        assert!(!resolver
            .shared
            .state
            .lock()
            .unwrap()
            .forward_by_key
            .contains_key(&"late.example.com".to_string()));

        // With room in the queue again, the same address gets its lookup.
        resolver.shared.queue.lock().unwrap().pop_front();
        resolver.warm_ip(late);
        assert!(is_cached(late));
        assert_eq!(queue_len(), MAX_DNS_QUEUE);
    }

    #[test]
    fn private_addresses_are_never_queued_for_a_lookup() {
        let resolver = DnsResolver::with_queue([]);
        for ip in ["192.168.0.169", "10.0.0.7", "100.101.102.103", "fd00::7"] {
            let ip: IpAddr = ip.parse().unwrap();
            resolver.warm_ip(ip);
            let label = resolver.resolve_label(ip, "", 22);
            assert!(label.contains("(LAN)") || label.contains("VPN"), "{label}");
        }
        assert_eq!(resolver.shared.queue.lock().unwrap().len(), 0);
    }

    /// A resolver like [`DnsResolver::offline`], without what that one
    /// reads from this machine's `/etc/hosts` and `~/.ssh/config`.
    fn offline_resolver(local: &[(IpAddr, &str)]) -> DnsResolver {
        let mut resolver = DnsResolver::with_entries_and_hints(
            [],
            local.iter().map(|&(ip, name)| (ip, name.to_string())),
            [],
        );
        resolver.name_by_address = true;
        resolver
    }

    #[test]
    fn the_offline_resolver_asks_nothing_and_shows_addresses() {
        let public: IpAddr = "93.184.216.34".parse().unwrap();
        let public6: IpAddr = "2606:2800:220:1::1".parse().unwrap();
        let named: IpAddr = "203.0.113.7".parse().unwrap();
        let resolver = offline_resolver(&[(named, "build-box")]);
        let queue_len = || resolver.shared.queue.lock().unwrap().len();

        // Everything a sampler does with a resolver.
        resolver.warm_ip(public);
        resolver.hint_domains(&["api.example.org".to_string()]);
        let hints = ["api.example.org".to_string()];
        assert_eq!(
            resolver.resolve_label_for_domains(public, "", 443, &hints),
            "93.184.216.34"
        );
        assert_eq!(resolver.resolve_label(public, "", 22), "93.184.216.34:22");
        assert_eq!(
            resolver.resolve_label(public6, "", 443),
            "2606:2800:220:1::1"
        );
        assert_eq!(
            resolver.resolve_label(public6, "", 22),
            "[2606:2800:220:1::1]:22"
        );
        // Nothing was queued for a lookup, and nothing is marked as asked.
        assert_eq!(queue_len(), 0);
        let st = resolver.shared.state.lock().unwrap();
        assert!(!st.cache.contains_key(&public));
        assert!(!st
            .forward_by_key
            .contains_key(&"api.example.org".to_string()));
        drop(st);

        // What needs no lookup is named as before: the local files, the
        // built-in table, the special and the private ranges.
        assert_eq!(resolver.resolve_label(named, "", 443), "build-box");
        assert_eq!(
            resolver.resolve_label("1.1.1.1".parse().unwrap(), "", 443),
            "cloudflare.com"
        );
        assert_eq!(
            resolver.resolve_label("127.0.0.1".parse().unwrap(), "", 8080),
            "localhost:8080"
        );
        assert_eq!(
            resolver.resolve_label("192.168.1.20".parse().unwrap(), "", 443),
            "192.168.1.20 (LAN)"
        );

        // The resolver that may ask folds an address without a name into
        // one row until the answer is there; this one never gets an answer.
        let asking = DnsResolver::with_entries([]);
        assert_eq!(asking.resolve_label(public, "", 443), OTHER_HOSTS_LABEL);
    }

    #[test]
    fn the_process_wide_offline_resolver_has_no_worker_to_send_a_lookup() {
        let resolver = DnsResolver::offline();
        assert!(!resolver.spawn_worker);
        assert!(resolver.name_by_address);
        resolver.warm_ip("93.184.216.34".parse().unwrap());
        assert_eq!(resolver.shared.queue.lock().unwrap().len(), 0);
    }

    #[test]
    fn dns_cache_evicts_answers_but_keeps_what_is_still_pending() {
        let resolver = DnsResolver::with_queue([]);
        {
            let mut st = resolver.shared.state.lock().unwrap();
            for n in 0..MAX_DNS_CACHE as u32 {
                st.cache.insert(
                    public_ip(n),
                    DnsEntry::Resolved(Some("old.example".into())),
                    DnsEntry::is_resolved,
                );
            }
        }
        let fresh = public_ip(1_000_000);
        resolver.warm_ip(fresh);
        let st = resolver.shared.state.lock().unwrap();
        assert!(st.cache.contains_key(&fresh));
        assert!(st.cache.entries.len() <= MAX_DNS_CACHE);
        assert!(
            st.cache.entries.len() > MAX_DNS_CACHE / 2,
            "a full cache drops a batch, not everything"
        );
        assert!(
            !st.cache.contains_key(&public_ip(0)),
            "the oldest answer went"
        );
        assert!(st.cache.contains_key(&public_ip(MAX_DNS_CACHE as u32 - 1)));
    }

    #[test]
    fn etc_hosts_ssh_config_lan_and_asn_resolution_work_without_cross_process_leak() {
        let hosts = parse_etc_hosts(
            "\
127.0.0.1 localhost
0.0.0.0 ads.tracker.example
192.168.0.50 nas.home synology
10.20.30.40 internal-gitlab.corp.dev.
",
        );
        assert_eq!(
            hosts,
            vec![
                ("192.168.0.50".parse().unwrap(), "nas.home".into()),
                (
                    "10.20.30.40".parse().unwrap(),
                    "internal-gitlab.corp.dev".into()
                ),
            ]
        );

        let ssh_entries = parse_ssh_config(
            "\
Host *
  ServerAliveInterval 30

Host prod-box
  HostName 95.216.10.20

Host staging-api
  HostName ec2-3-92-129-183.compute-1.amazonaws.com
",
        );
        assert_eq!(
            ssh_entries,
            vec![
                SshConfigEntry {
                    alias: "prod-box".into(),
                    hostname: "95.216.10.20".into(),
                },
                SshConfigEntry {
                    alias: "staging-api".into(),
                    hostname: "ec2-3-92-129-183.compute-1.amazonaws.com".into(),
                },
            ]
        );
        assert_eq!(
            ssh_display_label("staging-api", "ec2-3-92-129-183.compute-1.amazonaws.com"),
            "staging-api"
        );

        let cf_shared: IpAddr = "104.18.19.125".parse().unwrap();
        let resolver = DnsResolver::with_entries_and_hints(
            [],
            [("95.216.10.20".parse().unwrap(), "prod-box".into())],
            [(
                "api.fireflies.ai".into(),
                "api.fireflies.ai".into(),
                vec![cf_shared],
            )],
        );

        // Process WITH `api.fireflies.ai` in `argv` gets the exact domain:
        assert_eq!(
            resolver.resolve_label_for_domains(cf_shared, "", 443, &["api.fireflies.ai".into()]),
            "api.fireflies.ai"
        );
        // Unrelated process on the same shared Cloudflare IP keeps `cloudflare.com`:
        assert_eq!(
            resolver.resolve_label_for_domains(cf_shared, "", 443, &[]),
            "cloudflare.com"
        );

        // SSH IP hint, LAN fallback, Tailscale fallback, and expanded ASN table:
        assert_eq!(
            resolver.resolve_label("95.216.10.20".parse().unwrap(), "", 22),
            "prod-box:22"
        );
        assert_eq!(
            resolver.resolve_label("192.168.0.169".parse().unwrap(), "", 54321),
            "192.168.0.169 (LAN)"
        );
        assert_eq!(
            resolver.resolve_label("192.168.0.1".parse().unwrap(), "", 53),
            "192.168.0.1:53 (LAN)"
        );
        assert_eq!(
            resolver.resolve_label("100.101.102.103".parse().unwrap(), "", 443),
            "100.101.102.103 (Tailscale/VPN)"
        );
        assert_eq!(
            resolver.resolve_label("fd7a:115c:a1e0::1234".parse().unwrap(), "", 22),
            "Tailscale:22"
        );
        assert_eq!(
            resolver.resolve_label("172.224.133.75".parse().unwrap(), "", 443),
            "akamai.net"
        );
        assert_eq!(
            resolver.resolve_label("75.2.76.8".parse().unwrap(), "", 443),
            "amazonaws.com"
        );
        assert_eq!(
            resolver.resolve_label("94.140.14.247".parse().unwrap(), "", 443),
            "adguard-dns.com"
        );
        assert_eq!(
            normalize_ptr_hostname("a172-224-133-75.source.akaquill.net"),
            Some("akamai.net".into())
        );
        assert_eq!(
            normalize_ptr_hostname("ae2c518386054b8a3.awsglobalaccelerator.com"),
            Some("amazonaws.com".into())
        );
    }

    #[test]
    fn read_pid_open_sockets_detects_live_tcp_and_udp_connections() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_srv_port = listener.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", tcp_srv_port)).unwrap();
        let _accepted = listener.accept().unwrap();
        let tcp_cli_port = client.local_addr().unwrap().port();

        let udp_srv = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_srv_port = udp_srv.local_addr().unwrap().port();
        let udp_cli = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        udp_cli.connect(("127.0.0.1", udp_srv_port)).unwrap();
        let udp_cli_port = udp_cli.local_addr().unwrap().port();

        let own_pid = std::process::id() as i32;
        let socks = read_pid_open_sockets(own_pid);
        let lo: IpAddr = "127.0.0.1".parse().unwrap();

        assert!(
            socks.iter().any(|s| {
                s.proto == PROTO_TCP
                    && s.local_port == tcp_cli_port
                    && s.remote_ip == lo
                    && s.remote_port == tcp_srv_port
            }),
            "expected connected TCP socket 127.0.0.1:{tcp_cli_port} -> 127.0.0.1:{tcp_srv_port} in {socks:?}"
        );
        assert!(
            socks.iter().any(|s| {
                s.proto == PROTO_UDP
                    && s.local_port == udp_cli_port
                    && s.remote_ip == lo
                    && s.remote_port == udp_srv_port
            }),
            "expected connected UDP socket 127.0.0.1:{udp_cli_port} -> 127.0.0.1:{udp_srv_port} in {socks:?}"
        );
    }
}
