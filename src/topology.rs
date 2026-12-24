//! CPU topology from the Apple Silicon device tree (`IODeviceTree:/cpus`).
//!
//! The kernel numbers logical CPUs in device-tree order, and that order is
//! chip-specific: M1–M4 list the efficiency cluster first, M5 Pro/Max list the
//! two "Performance" (`M`) clusters first and the "Super" (`P`) cluster last.
//! Anything indexed by logical CPU (Mach `host_processor_info`) or by logical
//! cluster (CLPC per-cluster reports) has to go through this table instead of
//! assuming an order.

use crate::cf_utils;
use crate::iokit_ffi::*;
use core_foundation::base::TCFType;
use core_foundation::number::CFNumber;
use core_foundation_sys::base::{CFGetTypeID, CFTypeRef};
use core_foundation_sys::data::{CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef};
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::number::{CFNumberGetTypeID, CFNumberRef};
use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};

/// One logical CPU as described by the device tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopoCpu {
    /// Kernel logical CPU number (index into `host_processor_info`).
    pub logical_cpu: u32,
    /// Kernel logical cluster number.
    pub cluster: u32,
    /// Device-tree `cluster-type`: `b'E'`, `b'M'` or `b'P'`.
    pub cluster_type: u8,
}

/// Which of macpow's two CPU buckets a cluster belongs to.
///
/// macpow keeps two tiers for display: the top tier (`pcpu_cluster`, every
/// device-tree `P` cluster) and everything below it (`ecpu_clusters`, the `E`
/// and `M` clusters). Power is metered per cluster, so a cluster is never
/// split between them: the M6's Performance (`M`) cores sit in one cluster
/// with its Super (`P`) cores and belong to the top tier with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    Low,
    High,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuTopology {
    /// Sorted by `logical_cpu`.
    pub cpus: Vec<TopoCpu>,
}

impl CpuTopology {
    /// Read the topology from the device tree. Empty when it can't be read;
    /// callers then fall back to their historical assumptions.
    pub fn read() -> Self {
        let mut cpus = read_cpus();
        cpus.sort_by_key(|c| c.logical_cpu);
        cpus.dedup_by_key(|c| c.logical_cpu);
        // Logical CPU ids must be dense (0..n) to be usable as indices.
        let dense = cpus
            .iter()
            .enumerate()
            .all(|(i, c)| c.logical_cpu as usize == i);
        if dense {
            Self { cpus }
        } else {
            Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cpus.is_empty()
    }

    /// Monotonic architectural rank across past and future Apple Silicon core types:
    /// `L` (Low-power island) < `E` (Efficiency) < `M` (Middle / M5 Pro-Max Performance)
    /// < `P` (Performance / M5 Pro-Max Super) < `S` (Super) < `U`/`X` (Ultra / Extreme).
    fn core_type_rank(cluster_type: u8) -> u8 {
        match cluster_type.to_ascii_uppercase() {
            b'L' => 0,
            b'E' => 1,
            b'M' => 2,
            b'P' => 3,
            b'S' => 4,
            b'U' | b'X' => 5,
            _ => 2,
        }
    }

    /// Whether the chip has cores of the device-tree type `cluster_type`.
    pub fn has_type(&self, cluster_type: u8) -> bool {
        self.cpus.iter().any(|c| c.cluster_type == cluster_type)
    }

    /// Rank of the fastest core type that shares a cluster with cores of type
    /// `cluster_type`; the type's own rank where it has clusters to itself.
    fn cluster_rank(&self, cluster_type: u8) -> u8 {
        let same_type = |c: &&TopoCpu| c.cluster_type.eq_ignore_ascii_case(&cluster_type);
        self.cpus
            .iter()
            .filter(same_type)
            .flat_map(|own| self.cpus.iter().filter(|c| c.cluster == own.cluster))
            .map(|c| Self::core_type_rank(c.cluster_type))
            .max()
            .unwrap_or_else(|| Self::core_type_rank(cluster_type))
    }

    fn top_rank(&self) -> Option<u8> {
        self.cpus
            .iter()
            .map(|c| Self::core_type_rank(c.cluster_type))
            .max()
    }

    /// Classifies a core-type letter (`b'L'`, `b'E'`, `b'M'`, `b'P'`, `b'S'`, `b'U'`)
    /// into `Tier::High` (the fastest tier present on this SoC) or `Tier::Low`
    /// (all tiers below the fastest tier). A type that shares its cluster with
    /// the fastest one is `Tier::High` too. When the device tree could not be read,
    /// `P`/`S`/`U`/`X` map to `Tier::High` and `L`/`E`/`M` map to `Tier::Low`.
    pub fn tier_for_letter(&self, cluster_type: u8) -> Tier {
        let rank = self.cluster_rank(cluster_type);
        if let Some(max_rank) = self.top_rank() {
            if rank >= max_rank {
                Tier::High
            } else {
                Tier::Low
            }
        } else if matches!(cluster_type.to_ascii_uppercase(), b'P' | b'S' | b'U' | b'X') {
            Tier::High
        } else {
            Tier::Low
        }
    }

    /// For each logical CPU: does it belong to the top tier (`pcpu_cluster`)?
    pub fn high_tier_mask(&self) -> Vec<bool> {
        self.cpus
            .iter()
            .map(|c| self.tier_for_letter(c.cluster_type) == Tier::High)
            .collect()
    }

    /// Logical clusters in kernel order, each mapped to `(tier, index within
    /// that tier)`. The index matches the cluster number in IOReport channel
    /// names (`MCPU0`/`MCPU1` → Low 0/1, `PCPU` → High 0).
    pub fn clusters(&self) -> Vec<(Tier, usize)> {
        let mut ids: Vec<(u32, u8)> = Vec::new();
        for c in &self.cpus {
            if !ids.iter().any(|(id, _)| *id == c.cluster) {
                ids.push((c.cluster, c.cluster_type));
            }
        }
        ids.sort_by_key(|(id, _)| *id);
        let (mut low, mut high) = (0usize, 0usize);
        ids.into_iter()
            .map(|(_, ty)| match self.tier_for_letter(ty) {
                Tier::Low => {
                    low += 1;
                    (Tier::Low, low - 1)
                }
                Tier::High => {
                    high += 1;
                    (Tier::High, high - 1)
                }
            })
            .collect()
    }

    /// Device-tree type letter of the smallest core in the low tier, if any.
    pub fn low_tier_type(&self) -> Option<u8> {
        self.cpus
            .iter()
            .filter(|c| self.tier_for_letter(c.cluster_type) == Tier::Low)
            .min_by_key(|c| Self::core_type_rank(c.cluster_type))
            .map(|c| c.cluster_type)
    }
}

/// Marketing names of macpow's two CPU tiers as `[low, high]`, taken from
/// `hw.perflevelN.name` (level 0 is the fastest). `["Efficiency",
/// "Performance"]` on M1–M4 and base M5, `["Performance", "Super"]` on M5
/// Pro/Max, `["Efficiency", "Performance+Super"]` on M6, whose two faster
/// levels share a cluster.
pub fn tier_names(topology: &CpuTopology) -> [String; 2] {
    let fallback = || ["Efficiency".to_string(), "Performance".to_string()];
    let count = sysctl_u32("hw.nperflevels").unwrap_or(0);
    if count < 2 {
        return fallback();
    }
    let levels: Vec<(String, usize)> = (0..count)
        .filter_map(|i| {
            let name = sysctl_string(&format!("hw.perflevel{i}.name"))?;
            let cpus = sysctl_u32(&format!("hw.perflevel{i}.logicalcpu_max")).unwrap_or(0);
            Some((name, cpus as usize))
        })
        .filter(|(name, _)| !name.is_empty())
        .collect();
    if levels.len() != count as usize {
        return fallback();
    }
    let high_cpus = topology.high_tier_mask().iter().filter(|h| **h).count();
    group_level_names(&levels, high_cpus)
}

/// Join the names of the performance levels (fastest first, each with its
/// number of CPUs) into `[low, high]`. The top tier takes the levels that make
/// up its `high_cpus` CPUs. If no number of levels does (the topology could
/// not be read), it takes the fastest level alone.
fn group_level_names(levels: &[(String, usize)], high_cpus: usize) -> [String; 2] {
    let high_levels = (1..levels.len())
        .find(|&n| levels[..n].iter().map(|(_, cpus)| cpus).sum::<usize>() == high_cpus)
        .unwrap_or(1);
    // Slowest first inside a tier, e.g. "Performance+Super".
    let join = |levels: &[(String, usize)]| {
        let names: Vec<&str> = levels.iter().rev().map(|(name, _)| name.as_str()).collect();
        names.join("+")
    };
    let (high, low) = levels.split_at(high_levels.min(levels.len()));
    [join(low), join(high)]
}

/// Major version of the running macOS (`27` for 27.0.1).
pub fn os_major_version() -> Option<u32> {
    sysctl_string("kern.osproductversion")?
        .split('.')
        .next()?
        .parse()
        .ok()
}

/// A string property of the first IOKit service of class `class`, such as
/// `IOPlatformSerialNumber` of `IOPlatformExpertDevice`. `None` if there is
/// no such service or property, or the property is not a string.
pub fn registry_string(class: &str, key: &str) -> Option<String> {
    use core_foundation::string::CFString;
    let class = std::ffi::CString::new(class).ok()?;
    let key = CFString::new(key);
    // SAFETY: `class` is NUL-terminated. `IOServiceGetMatchingService`
    // consumes the matching dictionary; the service it returns is released
    // once. `key` outlives the call it is passed to. The property is owned
    // here (Create rule) and released once, after it was copied to a Rust
    // string; `cfstring_to_string` checks that it is a string at all.
    unsafe {
        let matching = IOServiceMatching(class.as_ptr());
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return None;
        }
        let value = IORegistryEntryCreateCFProperty(
            service,
            key.as_concrete_TypeRef(),
            std::ptr::null(),
            0,
        );
        IOObjectRelease(service);
        if value.is_null() {
            return None;
        }
        let text = cf_utils::cfstring_to_string(value as CFStringRef);
        cf_utils::cf_release(value);
        text
    }
}

/// String sysctl such as `hw.model`, read in-process with `sysctlbyname`.
/// `None` if the name is unknown or the value is not UTF-8.
pub fn sysctl_string(name: &str) -> Option<String> {
    let cname = std::ffi::CString::new(name).ok()?;
    let mut len: libc::size_t = 0;
    // SAFETY: `cname` is NUL-terminated. The first call passes no buffer and
    // only asks for the size; the second passes a buffer of exactly the
    // `len` bytes it is told about, and the kernel stores how many it wrote
    // back into `len`. No new value is set in either.
    unsafe {
        if libc::sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || len == 0
            || len > 256
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        if libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        buf.truncate(len);
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8(buf[..end].to_vec()).ok()
    }
}

pub fn sysctl_u32(name: &str) -> Option<u32> {
    sysctl_fixed(name).map(u32::from_ne_bytes)
}

/// 64-bit integer sysctl such as `hw.memsize`. `None` if the name is unknown
/// or the value has another width.
pub fn sysctl_u64(name: &str) -> Option<u64> {
    sysctl_fixed(name).map(u64::from_ne_bytes)
}

/// Read a sysctl whose value is exactly `N` bytes wide.
fn sysctl_fixed<const N: usize>(name: &str) -> Option<[u8; N]> {
    let cname = std::ffi::CString::new(name).ok()?;
    let mut val = [0u8; N];
    let mut len: libc::size_t = N;
    // SAFETY: `cname` is NUL-terminated, and `val` is writable for the `len`
    // (= N) bytes the kernel is told it may fill. No new value is set.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            val.as_mut_ptr() as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    // A narrower value would leave part of `val` unset, a wider one fails.
    (rc == 0 && len == N).then_some(val)
}

/// Read a device-tree property that may be a CFNumber or a little-endian CFData.
///
/// # Safety
/// `dict` must be null or a live CoreFoundation object. (The value is typed
/// by `CFGetTypeID` before it is read, and a `CFData` is only read after its
/// length was found to cover the 4 bytes taken.)
unsafe fn prop_u32(dict: CFDictionaryRef, key: &str) -> Option<u32> {
    let val: CFTypeRef = cf_utils::cfdict_get(dict, key);
    if val.is_null() {
        return None;
    }
    let ty = CFGetTypeID(val);
    if ty == CFNumberGetTypeID() {
        let n: CFNumber = TCFType::wrap_under_get_rule(val as CFNumberRef);
        n.to_i64().and_then(|v| u32::try_from(v).ok())
    } else if ty == CFDataGetTypeID() {
        let data = val as CFDataRef;
        let len = CFDataGetLength(data);
        if len < 4 {
            return None;
        }
        let p = CFDataGetBytePtr(data);
        let bytes = std::slice::from_raw_parts(p, 4);
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else {
        None
    }
}

/// Read the first byte of a device-tree string property (CFData or CFString).
///
/// # Safety
/// `dict` must be null or a live CoreFoundation object. (As in `prop_u32`,
/// the value is typed first, and a `CFData` is read only if it is not empty.)
unsafe fn prop_first_byte(dict: CFDictionaryRef, key: &str) -> Option<u8> {
    let val: CFTypeRef = cf_utils::cfdict_get(dict, key);
    if val.is_null() {
        return None;
    }
    let ty = CFGetTypeID(val);
    if ty == CFDataGetTypeID() {
        let data = val as CFDataRef;
        if CFDataGetLength(data) < 1 {
            return None;
        }
        Some(*CFDataGetBytePtr(data))
    } else if ty == CFStringGetTypeID() {
        cf_utils::cfstring_to_string(val as CFStringRef).and_then(|s| s.bytes().next())
    } else {
        None
    }
}

fn read_cpus() -> Vec<TopoCpu> {
    let mut out = Vec::new();
    // SAFETY: both strings are NUL-terminated. The `/cpus` entry, the
    // iterator over its children and every child are released exactly once,
    // on the early return as well. Each property dictionary is owned here,
    // read while it is alive and released once.
    unsafe {
        let parent = IORegistryEntryFromPath(0, b"IODeviceTree:/cpus\0".as_ptr() as *const i8);
        if parent == 0 {
            return out;
        }
        let mut iter: u32 = 0;
        if IORegistryEntryGetChildIterator(
            parent,
            b"IODeviceTree\0".as_ptr() as *const i8,
            &mut iter,
        ) != 0
        {
            IOObjectRelease(parent);
            return out;
        }
        loop {
            let entry = IOIteratorNext(iter);
            if entry == 0 {
                break;
            }
            let mut props = std::ptr::null_mut();
            if IORegistryEntryCreateCFProperties(entry, &mut props, std::ptr::null(), 0) == 0
                && !props.is_null()
            {
                let dict = props as CFDictionaryRef;
                let logical_cpu =
                    prop_u32(dict, "logical-cpu-id").or_else(|| prop_u32(dict, "cpu-id"));
                let cluster =
                    prop_u32(dict, "logical-cluster-id").or_else(|| prop_u32(dict, "cluster-id"));
                let cluster_type = prop_first_byte(dict, "cluster-type");
                if let (Some(logical_cpu), Some(cluster), Some(cluster_type)) =
                    (logical_cpu, cluster, cluster_type)
                {
                    out.push(TopoCpu {
                        logical_cpu,
                        cluster,
                        cluster_type: cluster_type.to_ascii_uppercase(),
                    });
                }
                cf_utils::cf_release(props as _);
            }
            IOObjectRelease(entry);
        }
        IOObjectRelease(iter);
        IOObjectRelease(parent);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topo(layout: &[(u32, u8, usize)]) -> CpuTopology {
        let mut cpus = Vec::new();
        for &(cluster, cluster_type, count) in layout {
            for _ in 0..count {
                cpus.push(TopoCpu {
                    logical_cpu: cpus.len() as u32,
                    cluster,
                    cluster_type,
                });
            }
        }
        CpuTopology { cpus }
    }

    #[test]
    fn m5_max_lists_performance_clusters_before_super() {
        let t = topo(&[(0, b'M', 6), (1, b'M', 6), (2, b'P', 6)]);
        let mask = t.high_tier_mask();
        assert_eq!(mask.iter().filter(|h| **h).count(), 6);
        assert!(mask[..12].iter().all(|h| !h));
        assert!(mask[12..].iter().all(|h| *h));
        assert_eq!(
            t.clusters(),
            vec![(Tier::Low, 0), (Tier::Low, 1), (Tier::High, 0)]
        );
        assert_eq!(t.low_tier_type(), Some(b'M'));
    }

    #[test]
    fn classic_layout_lists_efficiency_cluster_first() {
        let t = topo(&[(0, b'E', 4), (1, b'P', 4), (2, b'P', 4)]);
        assert_eq!(
            t.clusters(),
            vec![(Tier::Low, 0), (Tier::High, 0), (Tier::High, 1)]
        );
        assert_eq!(
            &t.high_tier_mask()[..5],
            &[false, false, false, false, true]
        );
        assert_eq!(t.low_tier_type(), Some(b'E'));
    }

    #[test]
    fn three_tier_low_bucket_reports_efficiency_type() {
        let t = topo(&[(0, b'M', 4), (1, b'E', 4), (2, b'P', 2)]);
        assert_eq!(t.low_tier_type(), Some(b'E'));
        assert_eq!(
            t.clusters(),
            vec![(Tier::Low, 0), (Tier::Low, 1), (Tier::High, 0)]
        );
    }

    /// Mac18,5 (M6): `cluster-type` of cpu0–11 is `EEEEEEPPMMMM`, and IOReport
    /// knows two CPU complexes, `EACC` and `PACC0`.
    #[test]
    fn m6_performance_cores_share_the_top_tier_with_super() {
        let t = topo(&[(0, b'E', 6), (1, b'P', 2), (1, b'M', 4)]);
        assert_eq!(t.clusters(), vec![(Tier::Low, 0), (Tier::High, 0)]);
        let mask = t.high_tier_mask();
        assert!(mask[..6].iter().all(|h| !h));
        assert!(mask[6..].iter().all(|h| *h));
        assert_eq!(t.tier_for_letter(b'E'), Tier::Low);
        assert_eq!(t.tier_for_letter(b'M'), Tier::High);
        assert_eq!(t.tier_for_letter(b'P'), Tier::High);
        assert_eq!(t.low_tier_type(), Some(b'E'));
    }

    #[test]
    fn level_names_follow_the_tier_split() {
        let levels = |l: &[(&str, usize)]| -> Vec<(String, usize)> {
            l.iter().map(|(n, c)| (n.to_string(), *c)).collect()
        };
        let m6 = levels(&[("Super", 2), ("Performance", 4), ("Efficiency", 6)]);
        assert_eq!(
            group_level_names(&m6, 6),
            ["Efficiency", "Performance+Super"]
        );
        // Three levels with a cluster each: the two slower ones share a tier.
        assert_eq!(
            group_level_names(&m6, 2),
            ["Efficiency+Performance", "Super"]
        );
        // Topology not read.
        assert_eq!(
            group_level_names(&m6, 0),
            ["Efficiency+Performance", "Super"]
        );
        let m5_max = levels(&[("Super", 6), ("Performance", 12)]);
        assert_eq!(group_level_names(&m5_max, 6), ["Performance", "Super"]);
        let m1 = levels(&[("Performance", 4), ("Efficiency", 4)]);
        assert_eq!(group_level_names(&m1, 4), ["Efficiency", "Performance"]);
    }

    #[test]
    fn empty_topology_yields_empty_views() {
        let t = CpuTopology::default();
        assert!(t.is_empty());
        assert!(t.high_tier_mask().is_empty());
        assert!(t.clusters().is_empty());
        assert_eq!(t.low_tier_type(), None);
        assert_eq!(t.tier_for_letter(b'E'), Tier::Low);
        assert_eq!(t.tier_for_letter(b'M'), Tier::Low);
        assert_eq!(t.tier_for_letter(b'P'), Tier::High);
        assert_eq!(t.tier_for_letter(b'S'), Tier::High);
    }

    #[test]
    fn future_super_s_and_low_power_l_tiers_rank_dynamically() {
        // Future 3-tier layout where explicit `S` ("Super") sits above `P` and `E`:
        let eps = topo(&[(0, b'E', 4), (1, b'P', 6), (2, b'S', 4)]);
        assert_eq!(
            eps.clusters(),
            vec![(Tier::Low, 0), (Tier::Low, 1), (Tier::High, 0)]
        );
        assert_eq!(eps.low_tier_type(), Some(b'E'));
        assert_eq!(eps.tier_for_letter(b'S'), Tier::High);
        assert_eq!(eps.tier_for_letter(b'P'), Tier::Low);

        // Future 2-tier `E` + `S` layout (without any `P` cluster):
        let es = topo(&[(0, b'E', 4), (1, b'S', 6)]);
        assert_eq!(es.clusters(), vec![(Tier::Low, 0), (Tier::High, 0)]);
        assert_eq!(es.high_tier_mask().iter().filter(|&&h| h).count(), 6);

        // Low-power media island `L` + `E` + `P`:
        let lep = topo(&[(0, b'L', 2), (1, b'E', 4), (2, b'P', 6)]);
        assert_eq!(lep.low_tier_type(), Some(b'L'));
        assert_eq!(
            lep.clusters(),
            vec![(Tier::Low, 0), (Tier::Low, 1), (Tier::High, 0)]
        );
    }

    // These names exist on every Mac, including CI virtual machines.
    #[test]
    fn sysctl_integers_are_read_only_at_their_own_width() {
        // hw.memsize is 64-bit, hw.ncpu is 32-bit.
        assert!(sysctl_u64("hw.memsize").is_some_and(|bytes| bytes >= 1 << 30));
        assert!(sysctl_u32("hw.ncpu").is_some_and(|n| (1..=1024).contains(&n)));
        assert_eq!(sysctl_u32("hw.memsize"), None);
        assert_eq!(sysctl_u64("hw.ncpu"), None);
    }

    #[test]
    fn sysctl_string_has_no_terminator_and_unknown_names_are_none() {
        let model = sysctl_string("hw.model").expect("hw.model");
        assert!(!model.is_empty());
        assert!(!model.contains('\0'));

        assert_eq!(sysctl_string("macpow.no.such.name"), None);
        assert_eq!(sysctl_u32("macpow.no.such.name"), None);
        assert_eq!(sysctl_u64("macpow.no.such.name"), None);
    }
}
