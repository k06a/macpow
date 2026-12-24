use crate::iokit_ffi::*;
use crate::types::{FanInfo, TempSensor};
use anyhow::{bail, Result};
use std::time::{Duration, Instant};

// ── SMC protocol structs (must match kernel layout exactly) ─────────────────

const KERNEL_INDEX_SMC: u32 = 2;
const SMC_CMD_READ_KEYINFO: u8 = 9;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_INDEX: u8 = 8;
/// `SmcKeyData::result` of a call that names a key the SMC does not have.
const SMC_RESULT_KEY_NOT_FOUND: u8 = 0x84;

/// Why an SMC call returned no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SmcCallError {
    /// The kernel could not deliver the call (`kern_return_t`).
    Kernel(i32),
    /// The SMC has no such key.
    KeyNotFound,
    /// The SMC refused the call for another reason (`SmcKeyData::result`).
    Smc(u8),
}

impl std::fmt::Display for SmcCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Kernel(kr) => write!(f, "SMC call failed (0x{kr:x})"),
            Self::KeyNotFound => write!(f, "SMC key not present"),
            Self::Smc(code) => write!(f, "SMC refused the call (result 0x{code:02x})"),
        }
    }
}

impl std::error::Error for SmcCallError {}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct SmcVers {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct SmcPLimitData {
    version: u16,
    length: u16,
    cpu_p_limit: u32,
    gpu_p_limit: u32,
    mem_p_limit: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SmcKeyInfoData {
    pub data_size: u32,
    pub data_type: u32,
    pub data_attributes: u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct SmcKeyData {
    key: u32,
    vers: SmcVers,
    p_limit_data: SmcPLimitData,
    key_info: SmcKeyInfoData,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn fourcc(s: &str) -> u32 {
    let b = s.as_bytes();
    if b.len() < 4 {
        return 0;
    }
    (b[0] as u32) << 24 | (b[1] as u32) << 16 | (b[2] as u32) << 8 | (b[3] as u32)
}

fn fourcc_to_str(v: u32) -> String {
    let bytes = [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8];
    String::from_utf8_lossy(&bytes).into_owned()
}

/// FourCC for `flt ` (IEEE 754 float, with trailing space).
const TYPE_FLT: u32 = 0x666c7420; // 'f','l','t',' '
/// FourCC for `ioft` (unsigned fixed-point 48.16, little-endian).
const TYPE_IOFT: u32 = u32::from_be_bytes(*b"ioft");
/// FourCC for `sp78` (signed fixed-point 7.8).
const TYPE_SP78: u32 = 0x73703738;
/// FourCC for `ui32`.
#[cfg(test)]
const TYPE_UI32: u32 = 0x75693332;

/// Decode the payload of a numeric SMC key (`flt `, `ioft`, `sp78`).
///
/// Returns `None` for any other type and for a payload shorter than its type
/// needs: reading such bytes as a float would produce a number that looks
/// like a measurement but is not one.
fn decode_f32(data_type: u32, payload: &[u8]) -> Option<f32> {
    match data_type {
        TYPE_FLT => Some(f32::from_le_bytes(payload.get(..4)?.try_into().ok()?)),
        TYPE_IOFT => {
            let raw = u64::from_le_bytes(payload.get(..8)?.try_into().ok()?);
            Some(raw as f32 / 65536.0)
        }
        TYPE_SP78 => {
            let raw = i16::from_be_bytes(payload.get(..2)?.try_into().ok()?);
            Some(raw as f32 / 256.0)
        }
        _ => None,
    }
}

// ── Raw key dump ─────────────────────────────────────────────────────────────

/// One enumerated SMC key plus its raw type info and payload bytes.
/// Output of [`SmcConnection::dump_all`].
#[derive(Clone)]
pub struct RawSmcEntry {
    /// Four-character key name, e.g. "PSTR", "PBwo", "TC0c".
    pub key: String,
    /// Four-character type tag as the SMC spells it, padding included:
    /// "flt ", "sp78", "ui32", "ui8 ".
    pub data_type: String,
    /// Number of valid payload bytes (≤ 32).
    pub data_size: u32,
    /// Raw 32-byte SMC payload buffer (only the first `data_size` bytes are valid).
    pub bytes: [u8; 32],
    /// The payload was taken out ([`Self::redact`]): `bytes` is all zeros
    /// and stands for nothing.
    pub redacted: bool,
}

impl RawSmcEntry {
    /// The valid part of the payload.
    pub fn payload(&self) -> &[u8] {
        &self.bytes[..(self.data_size as usize).min(32)]
    }

    /// Takes the payload out, for a key that identifies the machine. The
    /// key, its type and its size stay; the bytes are overwritten, so that
    /// nothing printed from this entry afterwards can hold them.
    pub fn redact(&mut self) {
        self.bytes = [0; 32];
        self.redacted = true;
    }

    /// Format the payload as space-separated lowercase hex pairs; `xx` for
    /// each byte of a redacted one.
    pub fn bytes_hex(&self) -> String {
        let n = (self.data_size as usize).min(32);
        let mut s = String::with_capacity(n * 3);
        for (i, b) in self.bytes[..n].iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            if self.redacted {
                s.push_str("xx");
            } else {
                s.push_str(&format!("{:02x}", b));
            }
        }
        s
    }

    /// Decode the payload to a human-readable string for the well-known SMC types.
    /// Mirrors iSMC's decoding for cross-reference with their `reports/` dumps,
    /// except for the byte order of integers (see [`decode_smc_value`]).
    /// Returns an empty string for types we don't understand — the caller can
    /// still show the raw hex.
    pub fn decoded(&self) -> String {
        if self.redacted {
            return String::new();
        }
        let mut bytes = self.bytes;
        if is_big_endian_key(&self.key) {
            // Reversed, a big-endian integer is the little-endian one that
            // decode_smc_value reads.
            let n = (self.data_size as usize).min(32);
            bytes[..n].reverse();
        }
        decode_smc_value(&self.data_type, &bytes, self.data_size)
    }
}

/// Whether an integer key is big-endian, unlike most Apple Silicon SMC
/// integers. The byte order is a property of the key, not of its type, so
/// this lists the keys that were checked on a Mac17,7 (M5 Max) against a
/// source outside the SMC:
/// * `#KEY` – the count the key enumeration walks.
/// * `RBID`, `RCID`, `RCRV` – `board-id`, `chip-id` and `chip-revision` of
///   the device tree. `RBRV` (board revision) has nothing to compare with and
///   is listed as the fourth key of that boot-identity group.
/// * `D<n>CF`, `D<n>CR`, `D<n>Rc`, `D<n>FV`, `D<n>Ac` – `SrdyCount`,
///   `SrdoCount`, `HardResetCount`, `FwVersion` and `ActiveContractRdo` of
///   USB-C port controller n in the registry (`PortController…` properties).
///   Their neighbours `D<n>CA`/`D<n>CD` (attach/detach count) are
///   little-endian.
fn is_big_endian_key(key: &str) -> bool {
    match key.as_bytes() {
        b"#KEY" | b"RBID" | b"RBRV" | b"RCID" | b"RCRV" => true,
        [b'D', b'1'..=b'9', field @ ..] => {
            matches!(field, b"CF" | b"CR" | b"Rc" | b"FV" | b"Ac")
        }
        _ => false,
    }
}

/// Decode raw SMC payload bytes for known type tags.
///
/// Supported families (from iSMC's `smc/conv.go`, GPL-3.0):
/// * `flt`      – IEEE 754 float, little-endian
/// * `ioft`     – 48.16 unsigned fixed-point, little-endian
/// * `fp1f`–`fpe2` – unsigned fixed-point Q*.* (big-endian)
/// * `sp1e`–`spf0` – signed fixed-point Q*.* (big-endian)
/// * `ui8`/`ui16`/`ui32`/`hex_` – little-endian unsigned integer (payloads of
///   up to 4 bytes; a longer `hex_` blob has no single value)
/// * `si8`/`si16`/`si32` – little-endian signed integer
/// * `flag`     – 0/1 boolean (rendered as "true"/"false")
/// * `pwm`      – 16-bit big-endian, as a percentage of 65536
///
/// iSMC reads integers big-endian, the Intel SMC convention. On Apple Silicon
/// most are little-endian: `B0CT` (battery cycle count, `ui16`) with bytes
/// `f1 00` is 241, as the battery registry entry confirms. The keys known to
/// be big-endian anyway are handled by [`RawSmcEntry::decoded`]; for any other
/// key the raw bytes printed next to the value remain the reference.
pub fn decode_smc_value(data_type: &str, bytes: &[u8; 32], size: u32) -> String {
    if size == 0 {
        return String::new();
    }
    let n = (size as usize).min(32);
    let buf = &bytes[..n];
    let t = data_type.trim_end_matches(['\0', ' ']);

    match t {
        "flt" => {
            if n < 4 {
                return String::new();
            }
            let v = f32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            format!("{}", v)
        }
        "ioft" => {
            if n < 8 {
                return String::new();
            }
            let raw = u64::from_le_bytes([
                buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
            ]);
            format!("{}", raw as f32 / 65536.0)
        }
        "ui8" | "ui16" | "ui32" | "hex_" => match le_uint(buf) {
            Some(v) => format!("{}", v),
            None => String::new(),
        },
        "si8" => format!("{}", buf[0] as i8),
        "si16" => {
            if n < 2 {
                return String::new();
            }
            format!("{}", i16::from_le_bytes([buf[0], buf[1]]))
        }
        "si32" => {
            if n < 4 {
                return String::new();
            }
            format!("{}", i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
        }
        "flag" => format!("{}", le_uint(buf) == Some(1)),
        "pwm" => {
            if n < 2 {
                return String::new();
            }
            let raw = u16::from_be_bytes([buf[0], buf[1]]);
            format!("{:.1}%", raw as f32 * 100.0 / 65536.0)
        }
        other => match fp_divisor(other) {
            Some((div, signed)) => {
                if n < 2 {
                    return String::new();
                }
                let raw = u16::from_be_bytes([buf[0], buf[1]]);
                let v = if signed {
                    raw as i16 as f32 / div
                } else {
                    raw as f32 / div
                };
                format!("{}", v)
            }
            None => String::new(),
        },
    }
}

/// Little-endian unsigned integer made of the whole payload.
///
/// `None` when the payload is empty or longer than 4 bytes: a `hex_` blob can
/// be up to 32 bytes of packed fields, and a number built from its first four
/// would be an invented value.
fn le_uint(buf: &[u8]) -> Option<u32> {
    if buf.is_empty() || buf.len() > 4 {
        return None;
    }
    let mut le = [0u8; 4];
    le[..buf.len()].copy_from_slice(buf);
    Some(u32::from_le_bytes(le))
}

/// Returns `(divisor, signed)` for fixed-point fp/sp type tags.
/// Naming convention: the digit pair encodes the integer/fraction split, e.g.
/// `sp78` is signed Q7.8 → divisor 256 (= 1<<8), `fpe2` is unsigned Q14.2 → divisor 4 (= 1<<2).
fn fp_divisor(t: &str) -> Option<(f32, bool)> {
    if t.len() != 4 {
        return None;
    }
    let bytes = t.as_bytes();
    let signed = match bytes[0] {
        b'f' if bytes[1] == b'p' => false,
        b's' if bytes[1] == b'p' => true,
        _ => return None,
    };
    let frac = match bytes[3] {
        c @ b'0'..=b'9' => (c - b'0') as u32,
        c @ b'a'..=b'f' => (c - b'a' + 10) as u32,
        _ => return None,
    };
    let div = (1u32 << frac) as f32;
    Some((div, signed))
}

/// Number of keys an enumeration walks for a reported `#KEY` value.
///
/// Single-die Apple Silicon Macs report 1,500–3,900 keys (3,864 on an M5 Max);
/// 2-die Ultra and future 4-die Extreme configurations scale up to ~8,000–16,000
/// keys. Capping at 32,768 gives 8× headroom over M5 Max while preventing a
/// corrupt SMC count from issuing millions of kernel calls.
fn bounded_key_count(reported: u32) -> u32 {
    reported.min(32_768)
}

/// Category of the temperature sensors whose key matches none of the known
/// prefixes: 147 of the 351 sensors of an M5 Max.
pub const TEMP_CATEGORY_OTHER: &str = "Other";

/// Category of a temperature key, chosen by its prefix; "Other" when no prefix
/// is listed.
fn temp_category(key: &str) -> &'static str {
    // Longer prefixes first:
    // - TPMP / TPSP / TMVR / TVMR are Master/Slave PMIC & 3.8V AON VRM inductors
    //   (Apple schematic: "SLAVEPMU,BUCK10INDUCTORPROXIMITY(TPSP)", "3.8VAONVR(TMVR)").
    // - Ts0P / Ts1P / Ts0S are Palmrest / Trackpad skin sensors (~33-35 °C).
    // - TH0a/b, TH1a/b, TN0* are dual-bank NAND SSD controller & flash sensors.
    const PREFIXES: &[(&str, &str)] = &[
        ("TPMP", "VRM"),
        ("TPSP", "VRM"),
        ("TMVR", "VRM"),
        ("TVMR", "VRM"),
        ("Ts0P", "Trackpad"),
        ("Ts1P", "Trackpad"),
        ("Ts0S", "Trackpad"),
        ("TH0a", "SSD"),
        ("TH0b", "SSD"),
        ("TH1a", "SSD"),
        ("TH1b", "SSD"),
        ("TN0", "SSD"),
        ("TD", "Display"),
        ("Tp", "CPU"),
        ("Te", "CPU"),
        ("Tg", "GPU"),
        ("Ts", "SSD"),
        ("Tm", "Memory"),
        ("TB", "Battery"),
        ("Tw", "Wireless"),
        // Keys are case-sensitive: the wireless sensor of an M5 Max is `TW0P`,
        // which "Tw" does not match.
        ("TW", "Wireless"),
        ("Ta", "ANE"),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| key.starts_with(prefix))
        .map_or(TEMP_CATEGORY_OTHER, |(_, category)| category)
}

/// Discovered metadata of one SMC temperature sensor, cached across samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredTempKey {
    key_fcc: u32,
    key: String,
    category: &'static str,
    info: SmcKeyInfoData,
}

struct TempSensorSlot {
    spec: DiscoveredTempKey,
    /// The last plausible reading and when it was taken.
    last_good: Option<(f32, Instant)>,
}

impl TempSensorSlot {
    /// What to report for this sensor after a read at `now` that returned
    /// `fresh` (`None`: the read failed). A plausible value is reported and
    /// remembered; otherwise the remembered one is reported as stale, until
    /// it is older than [`TEMP_CACHE_MAX_AGE`].
    fn reading(&mut self, fresh: Option<f32>, now: Instant) -> Option<TempSensor> {
        let sensor = |value_celsius: f32, stale: bool| TempSensor {
            key: self.spec.key.clone(),
            category: self.spec.category.to_string(),
            value_celsius,
            stale,
        };
        if let Some(value) = fresh.filter(|v| *v > 0.0 && *v < 150.0) {
            let reading = sensor(value, false);
            self.last_good = Some((value, now));
            return Some(reading);
        }
        match self.last_good {
            Some((value, at)) if now.saturating_duration_since(at) <= TEMP_CACHE_MAX_AGE => {
                Some(sensor(value, true))
            }
            _ => None,
        }
    }
}

/// How long the last good reading of a temperature sensor stands in for one
/// that fails or is out of range. It bridges a read miss, which lasts a
/// sample or two; a sensor that stays silent longer (its block was powered
/// down) is left out rather than shown at a temperature it no longer has.
const TEMP_CACHE_MAX_AGE: Duration = Duration::from_secs(10);

/// The discovered temperature sensors that are read on every sample.
///
/// Without `uncategorized` the sensors of no known category are left out, but
/// only where categorized ones exist: on a Mac whose sensors are all unknown
/// to macpow, an empty list would look like a discovery that never finished.
fn selected_temp_keys(
    mut keys: Vec<DiscoveredTempKey>,
    uncategorized: bool,
) -> Vec<DiscoveredTempKey> {
    let known = |k: &DiscoveredTempKey| k.category != TEMP_CATEGORY_OTHER;
    if !uncategorized && keys.iter().any(known) {
        keys.retain(known);
    }
    keys
}

// ── public interface ─────────────────────────────────────────────────────────

pub struct SmcConnection {
    conn: u32,
    temp_slots: Option<Vec<TempSensorSlot>>,
    /// Whether `read_temperatures` covers the sensors of no known category.
    uncategorized_temps: bool,
    /// Caches `Some(info)` for present SMC keys and `None` for keys absent on
    /// this Mac so probing fallback rail keys never triggers repeated kernel traps.
    key_info_cache: std::collections::HashMap<u32, Option<SmcKeyInfoData>>,
    cached_num_fans: Option<u32>,
}

impl SmcConnection {
    pub fn open() -> Result<Self> {
        // SAFETY: the class name is NUL-terminated. `IOServiceGetMatchingService`
        // consumes the matching dictionary, and the service handle it returns
        // is released right after `IOServiceOpen`, on both of its outcomes.
        unsafe {
            let matching = IOServiceMatching(b"AppleSMC\0".as_ptr() as *const i8);
            if matching.is_null() {
                bail!("SMC: IOServiceMatching returned null");
            }
            let service = IOServiceGetMatchingService(0, matching);
            if service == 0 {
                bail!("SMC: no AppleSMC service found");
            }

            let mut conn: u32 = 0;
            let kr = IOServiceOpen(service, mach_task_self(), 0, &mut conn);
            IOObjectRelease(service);
            if kr != 0 {
                bail!("SMC: IOServiceOpen failed (0x{:x})", kr);
            }
            Ok(Self {
                conn,
                temp_slots: None,
                uncategorized_temps: true,
                key_info_cache: std::collections::HashMap::new(),
                cached_num_fans: None,
            })
        }
    }

    /// Start async temperature key discovery. Call `finish_temp_discovery`
    /// later to collect results without blocking.
    pub fn start_temp_discovery(&self) -> std::thread::JoinHandle<Vec<DiscoveredTempKey>> {
        // The thread enumerates over a connection of its own, so its thousands
        // of calls never delay a sample on `self`. It is an ordinary
        // `SmcConnection`: dropping it when the closure returns closes the
        // connection and frees its key-info cache.
        std::thread::spawn(|| match Self::open() {
            Ok(mut smc) => smc.discover_temp_keys(),
            Err(_) => Vec::new(),
        })
    }

    pub fn finish_temp_discovery(
        &mut self,
        handle: std::thread::JoinHandle<Vec<DiscoveredTempKey>>,
    ) {
        if let Ok(keys) = handle.join() {
            let selected = selected_temp_keys(keys, self.uncategorized_temps);
            for k in &selected {
                self.key_info_cache.insert(k.key_fcc, Some(k.info));
            }
            self.temp_slots = Some(
                selected
                    .into_iter()
                    .map(|spec| TempSensorSlot {
                        spec,
                        last_good: None,
                    })
                    .collect(),
            );
        }
    }

    /// Whether `read_temperatures` also reads the sensors of no known category
    /// ([`TEMP_CATEGORY_OTHER`]). It does unless told otherwise. Every sensor
    /// costs a system call per reading, so a caller that only uses the
    /// categorized ones saves that share of the calls by turning this off.
    /// Takes effect when the key discovery is finished, so call it before
    /// [`Self::finish_temp_discovery`].
    pub fn set_uncategorized_temps(&mut self, read: bool) {
        self.uncategorized_temps = read;
    }

    /// One call into the SMC. `Ok` only for a call the SMC itself answered:
    /// the kernel reports success for any call it could deliver, and the SMC
    /// then says in `result` whether it honoured it. The payload of a refused
    /// call is all zeros, which would decode as a reading of 0. Measured on
    /// an M5 Max: a key that does not exist returns `kr = 0` with
    /// `result = 0x84`, a read with a wrong key size `kr = 0` with `0x89`.
    fn call(&self, input: &SmcKeyData) -> std::result::Result<SmcKeyData, SmcCallError> {
        let mut output = SmcKeyData::default();
        let mut out_size = std::mem::size_of::<SmcKeyData>();
        // SAFETY: `input` and `output` are `SmcKeyData`, the struct this
        // selector of the AppleSMC user client takes and returns, and the
        // sizes passed are their sizes. `self.conn` is open until `Drop`.
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                KERNEL_INDEX_SMC,
                input as *const SmcKeyData as *const u8,
                std::mem::size_of::<SmcKeyData>(),
                &mut output as *mut SmcKeyData as *mut u8,
                &mut out_size,
            )
        };
        if kr != 0 {
            return Err(SmcCallError::Kernel(kr));
        }
        match output.result {
            0 => Ok(output),
            SMC_RESULT_KEY_NOT_FOUND => Err(SmcCallError::KeyNotFound),
            code => Err(SmcCallError::Smc(code)),
        }
    }

    fn lookup_key_info_opt(&mut self, key: u32) -> Option<SmcKeyInfoData> {
        if let Some(&cached) = self.key_info_cache.get(&key) {
            return cached;
        }
        let mut input = SmcKeyData::default();
        input.key = key;
        input.data8 = SMC_CMD_READ_KEYINFO;
        let found = match self.call(&input) {
            Ok(out) => Some(out.key_info).filter(|info| info.data_size > 0 && info.data_type != 0),
            Err(SmcCallError::KeyNotFound) => None,
            // The call itself failed, which says nothing about the key.
            // Remembering "absent" here would take the sensor away for as
            // long as the process runs; ask again on the next reading.
            Err(SmcCallError::Kernel(_) | SmcCallError::Smc(_)) => return None,
        };
        self.key_info_cache.insert(key, found);
        found
    }

    /// Whether this Mac's SMC has `key`, whatever it reads at the moment.
    /// `false` also while a failing call leaves that unknown.
    pub fn has_key(&mut self, key_str: &str) -> bool {
        self.lookup_key_info_opt(fourcc(key_str)).is_some()
    }

    fn read_key_info(&mut self, key: u32) -> Result<SmcKeyInfoData> {
        self.lookup_key_info_opt(key)
            .ok_or_else(|| anyhow::anyhow!("SMC key not present"))
    }

    fn read_key_raw_opt(&mut self, key_str: &str) -> Option<(SmcKeyInfoData, [u8; 32])> {
        let key = fourcc(key_str);
        let info = self.lookup_key_info_opt(key)?;
        let mut input = SmcKeyData::default();
        input.key = key;
        input.data8 = SMC_CMD_READ_BYTES;
        input.key_info = info;
        let out = self.call(&input).ok()?;
        Some((info, out.bytes))
    }

    pub fn read_key_raw(&mut self, key_str: &str) -> Result<(SmcKeyInfoData, [u8; 32])> {
        self.read_key_raw_opt(key_str)
            .ok_or_else(|| anyhow::anyhow!("SMC key {:?} not present", key_str))
    }

    /// Allocation-free optional float read for hot polling loops (avoids formatting
    /// `anyhow::Error` strings when optional keys are absent on a given Mac).
    pub fn read_f32_opt(&mut self, key_str: &str) -> Option<f32> {
        let (info, bytes) = self.read_key_raw_opt(key_str)?;
        let size = (info.data_size as usize).min(bytes.len());
        decode_f32(info.data_type, &bytes[..size])
    }

    /// Read a float value from an SMC key (handles `flt `, `ioft`, `sp78` types).
    /// Fails for a key of any other type.
    pub fn read_f32(&mut self, key_str: &str) -> Result<f32> {
        let (info, bytes) = self.read_key_raw(key_str)?;
        let size = (info.data_size as usize).min(bytes.len());
        match decode_f32(info.data_type, &bytes[..size]) {
            Some(val) => Ok(val),
            None => bail!(
                "SMC key {:?}: cannot read type {:?} ({} bytes) as a float",
                key_str,
                fourcc_to_str(info.data_type),
                info.data_size
            ),
        }
    }

    // ── SMC key enumeration ────────────────────────────────────────────────

    /// Get total number of keys in the SMC.
    pub fn key_count(&self) -> u32 {
        let key = fourcc("#KEY");
        let mut input = SmcKeyData::default();
        input.key = key;
        input.data8 = SMC_CMD_READ_KEYINFO;
        if let Ok(out) = self.call(&input) {
            let info = out.key_info;
            // Now read the value
            let mut input2 = SmcKeyData::default();
            input2.key = key;
            input2.data8 = SMC_CMD_READ_BYTES;
            input2.key_info = info;
            if let Ok(out2) = self.call(&input2) {
                return u32::from_be_bytes([
                    out2.bytes[0],
                    out2.bytes[1],
                    out2.bytes[2],
                    out2.bytes[3],
                ]);
            }
        }
        0
    }

    /// Get the FourCC key at a given index.
    pub fn key_at_index(&self, index: u32) -> Option<u32> {
        let mut input = SmcKeyData::default();
        input.data8 = SMC_CMD_READ_INDEX;
        input.data32 = index;
        if let Ok(out) = self.call(&input) {
            if out.key != 0 {
                return Some(out.key);
            }
        }
        None
    }

    /// Enumerate every SMC key and return a snapshot of its type and bytes.
    /// Output order matches the SMC's internal index ordering (alphabetical).
    /// Skips keys whose info or value read fails.
    pub fn dump_all(&mut self) -> Vec<RawSmcEntry> {
        let count = bounded_key_count(self.key_count());
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Some(key_fcc) = self.key_at_index(i) else {
                continue;
            };
            let Ok((info, bytes)) = self.read_key_raw_by_fourcc(key_fcc) else {
                continue;
            };
            out.push(RawSmcEntry {
                key: fourcc_to_str(key_fcc),
                data_type: fourcc_to_str(info.data_type),
                data_size: info.data_size,
                bytes,
                redacted: false,
            });
        }
        out
    }

    fn read_key_raw_by_fourcc(&mut self, key: u32) -> Result<(SmcKeyInfoData, [u8; 32])> {
        let info = self.read_key_info(key)?;
        let mut input = SmcKeyData::default();
        input.key = key;
        input.data8 = SMC_CMD_READ_BYTES;
        input.key_info = info;
        let out = self.call(&input)?;
        Ok((info, out.bytes))
    }

    // ── temperatures ─────────────────────────────────────────────────────────

    /// Whether the search for temperature keys has finished, with or without
    /// finding any. Until then [`Self::read_temperatures`] returns nothing.
    pub fn temps_discovered(&self) -> bool {
        self.temp_slots.is_some()
    }

    pub fn read_temperatures(&mut self) -> Vec<TempSensor> {
        // Take the slot vector temporarily so that `self.call` can run while
        // the slots are borrowed, without a key lookup per sensor.
        let Some(mut slots) = self.temp_slots.take() else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut result = Vec::with_capacity(slots.len());
        for slot in &mut slots {
            let mut input = SmcKeyData::default();
            input.key = slot.spec.key_fcc;
            input.data8 = SMC_CMD_READ_BYTES;
            input.key_info = slot.spec.info;

            let fresh = self.call(&input).ok().and_then(|out| {
                let size = (slot.spec.info.data_size as usize).min(out.bytes.len());
                decode_f32(slot.spec.info.data_type, &out.bytes[..size])
            });
            if let Some(sensor) = slot.reading(fresh, now) {
                result.push(sensor);
            }
        }
        self.temp_slots = Some(slots);
        result
    }

    fn discover_temp_keys(&mut self) -> Vec<DiscoveredTempKey> {
        let count = bounded_key_count(self.key_count());
        (0..count)
            .filter_map(|i| {
                let key_fcc = self.key_at_index(i)?;
                ((key_fcc >> 24) as u8 == b'T').then_some(())?;
                let key = fourcc_to_str(key_fcc);
                let info = self.read_key_info(key_fcc).ok()?;
                (info.data_size > 0 && matches!(info.data_type, TYPE_FLT | TYPE_IOFT | TYPE_SP78))
                    .then_some(())?;
                let category = temp_category(&key);
                Some(DiscoveredTempKey {
                    key_fcc,
                    key,
                    category,
                    info,
                })
            })
            .collect()
    }

    // ── fans ─────────────────────────────────────────────────────────────────

    pub fn read_fans(&mut self) -> Vec<FanInfo> {
        let num_fans = match self.cached_num_fans {
            Some(n) => n,
            None => {
                let read = self
                    .read_key_raw_opt("FNum")
                    .filter(|(info, _)| info.data_size >= 1)
                    .map(|(_, bytes)| bytes[0] as u32);
                // A count is remembered once it is known: read, or the SMC
                // has no `FNum` at all. A read that merely failed is tried
                // again, or the fans would be gone for good after one miss.
                if read.is_some() || self.key_info_cache.get(&fourcc("FNum")) == Some(&None) {
                    self.cached_num_fans = Some(read.unwrap_or(0));
                }
                read.unwrap_or(0)
            }
        };

        (0..num_fans.min(8))
            .filter_map(|i| {
                let actual = self
                    .read_f32_opt(&format!("F{}Ac", i))
                    .filter(|rpm| rpm.is_finite())?;
                let min = self.read_f32_opt(&format!("F{}Mn", i)).unwrap_or(0.0);
                let max = self.read_f32_opt(&format!("F{}Mx", i)).unwrap_or(0.0);
                let power = if max > 0.0 {
                    let ratio = (actual / max).clamp(0.0, 1.0);
                    crate::metrics::MAX_FAN_W * ratio.powi(3)
                } else {
                    0.0
                };
                let smc_power_w = match (
                    self.read_f32_opt(&format!("F{}PV", i)),
                    self.read_f32_opt(&format!("F{}PC", i)),
                ) {
                    (Some(v), Some(c)) if v > 0.0 && c >= 0.0 && (v * c).is_finite() => Some(v * c),
                    _ => None,
                };
                Some(FanInfo {
                    id: i,
                    name: format!("Fan {}", i),
                    actual_rpm: actual,
                    min_rpm: min,
                    max_rpm: max,
                    estimated_power_w: power,
                    smc_power_w,
                })
            })
            .collect()
    }

    // ── system & board power rails ───────────────────────────────────────────

    fn read_first_pos(&mut self, keys: &[&str]) -> f32 {
        for &k in keys {
            if let Some(v) = self.read_f32_opt(k) {
                if v.is_finite() && v > 0.0 {
                    return v;
                }
            }
        }
        0.0
    }

    fn read_first_nonneg(&mut self, keys: &[&str]) -> Option<f32> {
        for &k in keys {
            if let Some(v) = self.read_f32_opt(k) {
                if v.is_finite() && v >= 0.0 {
                    return Some(v);
                }
            }
        }
        None
    }

    /// Reads physical SMC board power shunts (`VRM/PMIC`, `NAND SSD`, `5V S2`,
    /// `Keyboard LED`, `Speaker Amps`) for Kirchhoff decomposition of `PSTR`.
    pub fn read_power_rails(&mut self) -> crate::types::SmcRails {
        let soc_vrm_w = self.read_first_pos(&["PSVR"]);
        let mut mvr_3v8_w = self.read_first_pos(&["P3F2", "PMVC"]);
        let mut pmic_master_w = self.read_first_pos(&["PPMC"]);
        let mut pmic_behind_3v8 = false;
        if mvr_3v8_w == 0.0 {
            let rail_w = self.read_first_pos(&["PMVR"]);
            if pmic_master_w == 0.0 {
                pmic_master_w = self.read_first_pos(&["PPMR"]);
                pmic_behind_3v8 = rail_w > 0.0 && pmic_master_w > 0.0;
            }
            mvr_3v8_w = if pmic_behind_3v8 {
                past_pmic_w(rail_w, pmic_master_w)
            } else {
                rail_w
            };
        } else if pmic_master_w == 0.0 {
            pmic_master_w = self.read_first_pos(&["PPMR"]);
        }
        let pmic_slave_w = self.read_first_pos(&["PPSC"]);
        let vrm_input_w = soc_vrm_w + mvr_3v8_w + pmic_master_w + pmic_slave_w;

        let ssd_bank0_w = self.read_first_pos(&["PHCR"]) + self.read_first_pos(&["PH0R"]);
        let ssd_bank1_w = self.read_first_pos(&["PHDR"]) + self.read_first_pos(&["PH1R"]);
        let mut ssd_rail_w = ssd_bank0_w + ssd_bank1_w;
        if ssd_rail_w == 0.0 {
            ssd_rail_w = self.read_first_pos(&["PSDR"]);
        }

        let rail_5v_w = self.read_first_pos(&["P5SR", "PO5R"]);
        let keyboard_rail_w = self.read_first_nonneg(&["PFLR", "PKBC"]);
        let audio_rail_w = match (
            self.read_first_nonneg(&["PALR"]),
            self.read_first_nonneg(&["PARR"]),
        ) {
            (Some(l), Some(r)) => Some(l + r),
            (Some(l), None) => Some(l),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        };

        crate::types::SmcRails {
            soc_vrm_w,
            mvr_3v8_w,
            pmic_behind_3v8,
            pmic_master_w,
            pmic_slave_w,
            vrm_input_w,
            ssd_bank0_w,
            ssd_bank1_w,
            ssd_rail_w,
            rail_5v_w,
            keyboard_rail_w,
            audio_rail_w,
        }
    }

    /// Reads a power key (watts). `None` for a key this Mac does not have, a
    /// read that failed, and a value that is no power: one NaN or infinity
    /// added to a session total would stay in it for good.
    pub fn read_power_opt(&mut self, key_str: &str) -> Option<f32> {
        self.read_f32_opt(key_str)
            .filter(|watts| watts.is_finite() && *watts >= 0.0)
    }

    /// Whether this Mac has a NAND power rail, whatever it reads.
    pub fn has_ssd_rail(&mut self) -> bool {
        ["PHCR", "PH0R", "PHDR", "PH1R", "PSDR"]
            .iter()
            .any(|key| self.has_key(key))
    }

    /// Read total system power from SMC `PSTR` key (watts). Returns 0 if unavailable.
    pub fn read_system_power(&mut self) -> f32 {
        self.read_power_opt("PSTR").unwrap_or(0.0)
    }
}

/// What the 3.8 V rail (`PMVR`) delivers besides the primary PMIC (`PPMR`)
/// it feeds. The two are in series: on an M6 they read 20.0 W and 18.3 W while
/// the whole Mac drew 24.5 W, so adding them would count the PMIC twice. The
/// keys are not read at one instant, so the PMIC can briefly read more.
fn past_pmic_w(rail_w: f32, pmic_w: f32) -> f32 {
    (rail_w - pmic_w).max(0.0)
}

impl Drop for SmcConnection {
    fn drop(&mut self) {
        // SAFETY: `self.conn` came from `IOServiceOpen` in `open`, is owned
        // by this value alone and is closed nowhere else.
        unsafe {
            IOServiceClose(self.conn);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Payload bytes in these tests were captured with `macpow --dump-smc` on a
    // MacBook Pro Mac17,7 (M5 Max).

    #[test]
    fn a_pmic_behind_the_3v8_rail_is_counted_once() {
        // M6 (Mac18,1) under load: the regulators take in what the rail does.
        let (rail_w, pmic_w) = (20.0, 18.3);
        let input = past_pmic_w(rail_w, pmic_w) + pmic_w;
        assert!((input - rail_w).abs() < 1e-4);
        // Read apart during a load step.
        assert_eq!(past_pmic_w(18.0, 18.3), 0.0);
    }

    #[test]
    fn stale_temperature_stands_in_for_a_missed_read_only_for_a_while() {
        let mut slot = TempSensorSlot {
            spec: discovered(&["Tp00"]).remove(0),
            last_good: None,
        };
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);

        // Nothing to fall back on yet: a miss reports nothing.
        assert!(slot.reading(None, at(0)).is_none());

        let fresh = slot.reading(Some(78.0), at(1)).unwrap();
        assert_eq!((fresh.value_celsius, fresh.stale), (78.0, false));

        // A failed read and an implausible value are both bridged, as stale.
        for (missed, secs) in [(None, 2), (Some(0.0), 3), (Some(200.0), 11)] {
            let cached = slot.reading(missed, at(secs)).unwrap();
            assert_eq!(
                (cached.value_celsius, cached.stale),
                (78.0, true),
                "at {secs} s"
            );
        }
        // 10 s after the last good reading the sensor is no longer shown.
        assert!(slot.reading(None, at(12)).is_none());
        assert!(slot.reading(Some(0.0), at(600)).is_none());

        // A good reading brings it back, and the bridging starts over.
        assert!(!slot.reading(Some(41.5), at(601)).unwrap().stale);
        assert!(slot.reading(None, at(611)).unwrap().stale);
        assert!(slot.reading(None, at(612)).is_none());
    }

    #[test]
    fn a_refused_call_is_an_error_and_names_its_reason() {
        assert_eq!(SmcCallError::KeyNotFound.to_string(), "SMC key not present");
        assert_eq!(
            SmcCallError::Smc(0x89).to_string(),
            "SMC refused the call (result 0x89)"
        );
        assert_eq!(
            SmcCallError::Kernel(0xe00002c2u32 as i32).to_string(),
            "SMC call failed (0xe00002c2)"
        );
    }

    #[test]
    fn type_tags_spell_their_names() {
        assert_eq!(TYPE_FLT, fourcc("flt "));
        assert_eq!(TYPE_IOFT, fourcc("ioft"));
        assert_eq!(TYPE_SP78, fourcc("sp78"));
        assert_eq!(TYPE_UI32, fourcc("ui32"));
        assert_eq!(fourcc_to_str(TYPE_IOFT), "ioft");
    }

    #[test]
    fn decode_f32_reads_flt_little_endian() {
        // F0Ac: fan at 2330 rpm.
        assert_eq!(
            decode_f32(TYPE_FLT, &[0x00, 0xa0, 0x11, 0x45]),
            Some(2330.0)
        );
    }

    #[test]
    fn decode_f32_reads_ioft_as_48_16_fixed_point() {
        // TG0C and TG2B.
        assert_eq!(
            decode_f32(TYPE_IOFT, &[0x00, 0x00, 0x22, 0, 0, 0, 0, 0]),
            Some(34.0)
        );
        assert_eq!(
            decode_f32(TYPE_IOFT, &[0x00, 0x80, 0x22, 0, 0, 0, 0, 0]),
            Some(34.5)
        );
        // TG0B (ioft) and TB0T (flt) are the same battery temperature, read
        // in one dump: both payloads must decode to the same 36.8 °C.
        assert_eq!(
            decode_f32(TYPE_IOFT, &[0xcc, 0xcc, 0x24, 0, 0, 0, 0, 0]),
            decode_f32(TYPE_FLT, &[0x30, 0x33, 0x13, 0x42])
        );
        // The integer part is not limited to the low 32 bits.
        assert_eq!(
            decode_f32(TYPE_IOFT, &[0, 0, 0, 0, 0x01, 0, 0, 0]),
            Some(65536.0)
        );
    }

    #[test]
    fn decode_f32_reads_sp78_big_endian() {
        assert_eq!(decode_f32(TYPE_SP78, &[0x1e, 0x80]), Some(30.5));
        assert_eq!(decode_f32(TYPE_SP78, &[0xff, 0x80]), Some(-0.5));
    }

    #[test]
    fn decode_f32_rejects_types_that_are_not_floats() {
        // B0CT (battery cycle count) and #KEY (number of keys) are integers.
        assert_eq!(decode_f32(fourcc("ui16"), &[0xf1, 0x00]), None);
        assert_eq!(decode_f32(TYPE_UI32, &[0x00, 0x00, 0x0f, 0x18]), None);
        // "iof " with a space is not an SMC type, only "ioft" is.
        assert_eq!(
            decode_f32(fourcc("iof "), &[0x33, 0x33, 0x23, 0, 0, 0, 0, 0]),
            None
        );
    }

    #[test]
    fn decode_f32_rejects_payloads_shorter_than_the_type() {
        assert_eq!(decode_f32(TYPE_FLT, &[0x00, 0xa0, 0x11]), None);
        assert_eq!(decode_f32(TYPE_IOFT, &[0x33, 0x33, 0x23, 0x00]), None);
        assert_eq!(decode_f32(TYPE_SP78, &[0x1e]), None);
        assert_eq!(decode_f32(TYPE_FLT, &[]), None);
    }

    /// The decoded column of `--dump-smc` for one key, built the way
    /// `dump_all` builds its entries.
    fn dumped(key: &str, data_type: &str, payload: &[u8]) -> String {
        let mut bytes = [0u8; 32];
        bytes[..payload.len()].copy_from_slice(payload);
        RawSmcEntry {
            key: key.into(),
            data_type: data_type.into(),
            data_size: payload.len() as u32,
            bytes,
            redacted: false,
        }
        .decoded()
    }

    #[test]
    fn dump_decodes_integers_little_endian() {
        // The battery registry entry showed CycleCount 241 and DesignCapacity
        // 6249 next to these two payloads.
        assert_eq!(dumped("B0CT", "ui16", &[0xf1, 0x00]), "241");
        assert_eq!(dumped("B0DC", "ui16", &[0x69, 0x18]), "6249");
        // Battery voltage in mV and current in mA (negative: discharging).
        assert_eq!(dumped("B0AV", "ui16", &[0x54, 0x30]), "12372");
        assert_eq!(dumped("B0AC", "si16", &[0x51, 0xf9]), "-1711");
        assert_eq!(dumped("CHBV", "ui32", &[0x20, 0x11, 0x00, 0x00]), "4384");
        assert_eq!(dumped("TVDi", "si32", &[0x02, 0x00, 0x00, 0x00]), "2");
        assert_eq!(dumped("B0AP", "si32", &[0xd4, 0x83, 0xff, 0xff]), "-31788");
    }

    #[test]
    fn dump_decodes_single_byte_types() {
        assert_eq!(dumped("BRSC", "ui8 ", &[0x46]), "70");
        assert_eq!(dumped("AC-B", "si8 ", &[0xff]), "-1");
        assert_eq!(dumped("AC-S", "flag", &[0x01]), "true");
        assert_eq!(dumped("AC-E", "flag", &[0x00]), "false");
    }

    #[test]
    fn dump_decodes_short_hex_and_leaves_longer_blobs_as_raw_bytes() {
        // The battery registry entry showed ChemID 29795 and GaugeFlagRaw 192.
        assert_eq!(dumped("B0CI", "hex_", &[0x63, 0x74, 0x00, 0x00]), "29795");
        assert_eq!(dumped("B0FI", "hex_", &[0xc0, 0x00]), "192");
        // BTTA packs four 16-bit fields; it has no single value.
        assert_eq!(
            dumped("BTTA", "hex_", &[0x0c, 0, 0x0f, 0, 0x14, 0, 0x2d, 0]),
            ""
        );
    }

    #[test]
    fn dump_keeps_big_endian_keys_big_endian() {
        // 3864 keys; chip-id 0x6050, board-id 10 and chip-revision 0x11 in
        // the device tree.
        assert_eq!(dumped("#KEY", "ui32", &[0x00, 0x00, 0x0f, 0x18]), "3864");
        assert_eq!(dumped("RCID", "ui32", &[0x00, 0x00, 0x60, 0x50]), "24656");
        assert_eq!(dumped("RBID", "ui32", &[0x00, 0x00, 0x00, 0x0a]), "10");
        assert_eq!(dumped("RCRV", "ui32", &[0x00, 0x00, 0x00, 0x11]), "17");
        // The same bytes under any other key are little-endian.
        assert_eq!(
            dumped("CHBV", "ui32", &[0x00, 0x00, 0x0f, 0x18]),
            "403636224"
        );
    }

    #[test]
    fn dump_follows_the_byte_order_of_each_port_controller_key() {
        // Values of the PortController… registry properties of USB-C ports 1
        // and 3 at the time of the dump: SrdyCount 363 and 2344, SrdoCount
        // 285, HardResetCount 10, FwVersion 3211776, ActiveContractRdo
        // 327360712.
        assert_eq!(dumped("D1CF", "ui16", &[0x01, 0x6b]), "363");
        assert_eq!(dumped("D3CF", "ui16", &[0x09, 0x28]), "2344");
        assert_eq!(dumped("D1CR", "ui16", &[0x01, 0x1d]), "285");
        assert_eq!(dumped("D3Rc", "ui16", &[0x00, 0x0a]), "10");
        assert_eq!(dumped("D1FV", "hex_", &[0x00, 0x31, 0x02, 0x00]), "3211776");
        assert_eq!(
            dumped("D3Ac", "hex_", &[0x13, 0x83, 0x20, 0xc8]),
            "327360712"
        );
        // AttachCount 96 and 1034, DetachCount 97: little-endian neighbours.
        assert_eq!(dumped("D1CA", "ui16", &[0x60, 0x00]), "96");
        assert_eq!(dumped("D3CA", "ui16", &[0x0a, 0x04]), "1034");
        assert_eq!(dumped("D1CD", "ui16", &[0x61, 0x00]), "97");
    }

    #[test]
    fn big_endian_keys_are_matched_exactly() {
        assert!(is_big_endian_key("#KEY"));
        assert!(is_big_endian_key("RBRV"));
        assert!(is_big_endian_key("D9Ac"));
        // Not a port number, not a listed field, not four characters.
        assert!(!is_big_endian_key("DRCF"));
        assert!(!is_big_endian_key("D0CF"));
        assert!(!is_big_endian_key("D1CA"));
        assert!(!is_big_endian_key("D1C"));
        assert!(!is_big_endian_key("B0CT"));
        assert!(!is_big_endian_key(""));
    }

    #[test]
    fn dump_decodes_nothing_from_a_payload_shorter_than_its_type() {
        assert_eq!(dumped("B0AC", "si16", &[0x51]), "");
        assert_eq!(dumped("TVDi", "si32", &[0x02, 0x00]), "");
        assert_eq!(dumped("B0CT", "ui16", &[]), "");
    }

    #[test]
    fn dump_float_and_fixed_point_types_keep_their_byte_order() {
        assert_eq!(dumped("F0Ac", "flt ", &[0x00, 0xa0, 0x11, 0x45]), "2330");
        assert_eq!(dumped("TG0C", "ioft", &[0, 0, 0x22, 0, 0, 0, 0, 0]), "34");
        // Intel-era fixed point is big-endian.
        assert_eq!(dumped("TC0P", "sp78", &[0x1e, 0x80]), "30.5");
        assert_eq!(dumped("F0Ac", "fpe2", &[0x1c, 0x20]), "1800");
    }

    #[test]
    fn le_uint_reads_whole_payloads_of_up_to_four_bytes() {
        assert_eq!(le_uint(&[0x46]), Some(70));
        assert_eq!(le_uint(&[0xf1, 0x00]), Some(241));
        assert_eq!(le_uint(&[0x01, 0x02, 0x03]), Some(0x03_02_01));
        assert_eq!(le_uint(&[0xff; 4]), Some(u32::MAX));
        assert_eq!(le_uint(&[]), None);
        assert_eq!(le_uint(&[0; 5]), None);
    }

    #[test]
    fn temp_category_finds_the_wireless_sensor_in_either_case() {
        assert_eq!(temp_category("TW0P"), "Wireless");
        assert_eq!(temp_category("Tw0P"), "Wireless");
    }

    #[test]
    fn temp_category_keeps_every_other_prefix() {
        for (key, category) in [
            ("TPMP", "VRM"),
            ("TPSP", "VRM"),
            ("TMVR", "VRM"),
            ("TVMR", "VRM"),
            ("Ts0P", "Trackpad"),
            ("Ts1P", "Trackpad"),
            ("TH0a", "SSD"),
            ("TN01", "SSD"),
            ("TD00", "Display"),
            ("Tp00", "CPU"),
            ("Te05", "CPU"),
            ("Tg08", "GPU"),
            ("Ts00", "SSD"),
            ("Tm00", "Memory"),
            ("TB0T", "Battery"),
            ("Ta00", "ANE"),
        ] {
            assert_eq!(temp_category(key), category, "{key}");
        }
    }

    #[test]
    fn temp_category_is_other_for_unlisted_prefixes() {
        // Upper and lower case are different prefixes (TG is not Tg, TS is
        // not Ts), and TP alone is not the trackpad.
        for key in ["TG0B", "TS0P", "TPD0", "TR0Z", "TH0x", "TVMD", "Tf06"] {
            assert_eq!(temp_category(key), "Other", "{key}");
        }
    }

    fn discovered(keys: &[&str]) -> Vec<DiscoveredTempKey> {
        keys.iter()
            .map(|key| DiscoveredTempKey {
                key_fcc: fourcc(key),
                key: (*key).to_string(),
                category: temp_category(key),
                info: SmcKeyInfoData {
                    data_size: 4,
                    data_type: TYPE_FLT,
                    data_attributes: 0,
                },
            })
            .collect()
    }

    #[test]
    fn every_discovered_sensor_is_read_by_default() {
        let keys = discovered(&["Tp00", "TR0Z", "Tg08", "TH0x"]);
        assert_eq!(selected_temp_keys(keys.clone(), true), keys);
    }

    #[test]
    fn uncategorized_sensors_can_be_left_out() {
        let keys = discovered(&["Tp00", "TR0Z", "Tg08", "TH0x", "TW0P"]);
        assert_eq!(
            selected_temp_keys(keys, false),
            discovered(&["Tp00", "Tg08", "TW0P"])
        );
    }

    #[test]
    fn sensors_that_are_all_uncategorized_are_kept() {
        // Dropping them would leave no sensor at all, which a front end
        // cannot tell from a discovery that is still running.
        let keys = discovered(&["TR0Z", "TH0x", "TVMD"]);
        assert_eq!(selected_temp_keys(keys.clone(), false), keys);
        assert!(selected_temp_keys(Vec::new(), false).is_empty());
    }

    #[test]
    fn bounded_key_count_passes_real_counts_and_caps_corrupt_ones() {
        assert_eq!(bounded_key_count(0), 0);
        assert_eq!(bounded_key_count(3864), 3864);
        assert_eq!(bounded_key_count(16_384), 16_384);
        assert_eq!(bounded_key_count(32_768), 32_768);
        // The #KEY payload 00 00 0f 18 read in the wrong byte order.
        assert_eq!(bounded_key_count(0x180f_0000), 32_768);
        assert_eq!(bounded_key_count(u32::MAX), 32_768);
    }
}
