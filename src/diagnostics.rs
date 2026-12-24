//! What `macpow --dump`, `--dump-smc` and `--report` may publish.
#![forbid(unsafe_code)]
//!
//! The dumps are made to be attached to public issues and kept in `dumps/`.
//! The SMC holds things that identify one machine (the battery's serial
//! number, an attached charger's, the chip's ID), and every new model may add
//! one under a key nobody has seen. So its dump is redacted before it is
//! printed, and what is not known to be harmless counts as identifying:
//!
//! * the keys of [`SERIAL_KEYS`] always;
//! * any other key whose bytes hold one of the identifiers this process can
//!   read from the machine itself ([`machine_identifiers`]);
//! * any other key that has room for an identifier and is not in
//!   [`REVIEWED_KEYS`] ([`may_identify`]).
//!
//! The finished text of either dump is then searched for the machine's
//! identifiers once more, and is not printed if one is found.

use crate::smc::RawSmcEntry;
use crate::topology;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// SMC keys that identify a machine or its parts: `BMSN` and `bey0` are the battery's
/// (found on a Mac17,7 by searching its dump for the serial number that the
/// battery's registry entry shows), `D1is`–`D4is` the charger's on that port
/// (seen filled on a Mac18,1 with an Apple 70 W adapter). `RECI` reads like
/// the chip's unique ID (ECID) and `D1UI`–`D4UI` like the ports' UUIDs: they
/// differ on every machine dumped so far. So does `sPST`, four bytes without
/// a pattern: too short for [`may_identify`], so it is named here.
pub const SERIAL_KEYS: [&str; 12] = [
    "BMSN", "bey0", "D1is", "D2is", "D3is", "D4is", "RECI", "D1UI", "D2UI", "D3UI", "D4UI", "sPST",
];

/// Keys that have room for an identifier and were looked through in the dumps
/// of `dumps/`: they hold counters, clocks, addresses, tables, or a name or
/// number that belongs to a model. `#` stands for the number of a USB-C or
/// MagSafe port.
///
/// A key is added here after its payload was looked at on at least one
/// machine and says nothing about which machine that was. Payloads that
/// differ between machines without an explanation (`KDD0`, `KDD1`, `BMDA`,
/// `sEEC`) stay out, and so does the battery's date of manufacture (`BMDT`).
#[rustfmt::skip]
const REVIEWED_KEYS: &[&str] = &[
    // Battery: gauge model, state, charge tables, lifetime counters.
    "ACBI", "B0FG", "B0FH", "B0R1", "B0R2", "B0R3", "BAAC", "BACC", "BAST", "BDBI", "BFS0",
    "BL0A", "BL0B", "BL0C", "BL0D", "BLTP", "BMDN", "BTRA", "BTTA", "BTVA", "BUPT", "BVCA",
    "BVVA", "Bvta", "CHM2", "CHNC", "CMCR", "beq0", "beq8", "beqF", "bmA0", "bmA8", "bmAF",
    "bmQ0", "bmS0", "bwM0", "bwN0",
    // Ports: the charger's kind, model, versions, maker and power profiles.
    "D#DE", "D#DP", "D#JD", "D#PM", "D#if", "D#ih", "D#ii", "D#im", "D#in", "D#lg",
    // Clocks, and addresses that change with the system's version.
    "AOPb", "CLBT", "CLKM", "CLKU", "CLKo", "CLSD", "CLSP", "CLWK", "LGDA", "LGDS", "MEST",
    "ptdE",
    // System: board name, versions, wake and energy counters, test patterns.
    "EVPF", "MBSW", "MDSV", "MEPS", "MSXK", "MSXL", "MSXk", "MSXl", "MSxd", "MSxs", "RPlt",
    "SATC", "SATa", "SATb", "SATc", "SATd", "SATe", "SMB0", "SMB1", "SMB2", "SMB3", "SMB4",
    "zEAO", "zSAa", "zSBa", "zSDa", "zSEi", "zSEm", "zSEw", "zSLa", "zSPa",
];

/// SMC types that hold one measured number.
const MEASUREMENT_TYPES: [&str; 3] = ["flt ", "ioft", "sp78"];

/// Shorter than this, a value is found by accident in 3,700 payloads.
const MIN_IDENTIFIER_BYTES: usize = 6;

/// Something that tells this machine from every other, as bytes to look for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identifier {
    /// What it is, for messages. The value itself is never printed.
    pub what: &'static str,
    bytes: Vec<u8>,
}

impl Identifier {
    /// `None` for a value too short to search for.
    pub fn new(what: &'static str, bytes: impl Into<Vec<u8>>) -> Option<Self> {
        let bytes = bytes.into();
        (bytes.len() >= MIN_IDENTIFIER_BYTES).then_some(Self { what, bytes })
    }

    /// Whether `payload` holds the identifier: as it is, with its bytes in
    /// reverse order (integers are stored either way round), or, for text,
    /// in another letter case.
    pub fn is_in(&self, payload: &[u8]) -> bool {
        let reversed: Vec<u8> = self.bytes.iter().rev().copied().collect();
        payload.windows(self.bytes.len()).any(|window| {
            window == self.bytes || window == reversed || window.eq_ignore_ascii_case(&self.bytes)
        })
    }

    /// Whether the text of a dump holds the identifier: written out, or as
    /// the hex bytes a dump prints (`41 42 43`), in either byte order.
    pub fn is_in_text(&self, text: &str) -> bool {
        let hex = |bytes: &mut dyn Iterator<Item = &u8>| {
            bytes
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let lower = text.to_ascii_lowercase();
        let written = std::str::from_utf8(&self.bytes)
            .is_ok_and(|ascii| lower.contains(&ascii.to_ascii_lowercase()));
        written
            || lower.contains(&hex(&mut self.bytes.iter()))
            || lower.contains(&hex(&mut self.bytes.iter().rev()))
    }
}

/// The identifiers of this machine that can be read without privileges: its
/// serial number, its hardware UUID (as text and as its 16 bytes), the
/// battery's serial number and the MAC addresses of its network ports (as
/// text and as their 6 bytes). Whatever cannot be read is left out.
pub fn machine_identifiers() -> Vec<Identifier> {
    let platform = |key| topology::registry_string("IOPlatformExpertDevice", key);
    let uuid = platform("IOPlatformUUID");
    let uuid_bytes = uuid.as_deref().and_then(uuid_bytes);
    let mut found: Vec<Identifier> = [
        platform("IOPlatformSerialNumber").and_then(|s| Identifier::new("the serial number", s)),
        uuid.and_then(|s| Identifier::new("the hardware UUID", s)),
        uuid_bytes.and_then(|b| Identifier::new("the hardware UUID", b)),
        topology::registry_string("AppleSmartBattery", "Serial")
            .and_then(|s| Identifier::new("the battery's serial number", s)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let ports = crate::process_utils::command_output_timeout(
        "/usr/sbin/networksetup",
        &["-listallhardwareports"],
        std::time::Duration::from_secs(5),
    );
    if let Some(ports) = ports {
        found.extend(mac_identifiers(&String::from_utf8_lossy(&ports.stdout)));
    }
    found
}

/// The MAC addresses that `networksetup -listallhardwareports` lists, each as
/// text and as its bytes. One that is mostly zeros is left out: small
/// counters look the same.
fn mac_identifiers(hardware_ports: &str) -> Vec<Identifier> {
    let mut found = Vec::new();
    for line in hardware_ports.lines() {
        let Some(text) = line.trim().strip_prefix("Ethernet Address:") else {
            continue;
        };
        let text = text.trim();
        let bytes: Option<Vec<u8>> = text
            .split(':')
            .map(|pair| u8::from_str_radix(pair, 16).ok())
            .collect();
        let Some(bytes) = bytes.filter(|b| b.len() == 6) else {
            continue;
        };
        if bytes.iter().filter(|b| **b != 0).count() >= 4 {
            found.extend(Identifier::new("a MAC address", text));
            found.extend(Identifier::new("a MAC address", bytes));
        }
    }
    found
}

/// The 16 bytes of a UUID written as `A40C77BD-24A6-...`.
fn uuid_bytes(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|b| *b != b'-').collect();
    if digits.len() != 32 {
        return None;
    }
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// Whether a payload could identify the machine as far as anyone knows: it is
/// long enough for that, it is not a measurement, it is not empty, and its
/// key is not one of [`REVIEWED_KEYS`].
pub fn may_identify(entry: &RawSmcEntry) -> bool {
    let payload = entry.payload();
    let empty = payload.iter().all(|b| *b == 0) || payload.iter().all(|b| *b == 0xff);
    payload.len() >= MIN_IDENTIFIER_BYTES
        && !empty
        && !MEASUREMENT_TYPES.contains(&entry.data_type.as_str())
        && !is_reviewed(&entry.key)
}

fn is_reviewed(key: &str) -> bool {
    // `D1in` and `D4in` are one entry of the list, `D#in`.
    let port_key = match key.as_bytes() {
        [b'D', b'1'..=b'9', _, _] => key.get(2..).map(|rest| format!("D#{rest}")),
        _ => None,
    };
    REVIEWED_KEYS.contains(&port_key.as_deref().unwrap_or(key))
}

/// The SMC keys whose payload was taken out.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Blanked {
    /// Listed in [`SERIAL_KEYS`], or holding an identifier of this machine.
    pub identifying: Vec<String>,
    /// Not known to be harmless ([`may_identify`]).
    pub unknown: Vec<String>,
}

impl Blanked {
    pub fn is_empty(&self) -> bool {
        self.identifying.is_empty() && self.unknown.is_empty()
    }

    /// The keys and why they were blanked, for a message.
    pub fn summary(&self) -> String {
        let part = |keys: &[String], why: &str| {
            (!keys.is_empty()).then(|| format!("{} ({why})", keys.join(", ")))
        };
        [
            part(&self.identifying, "identify this Mac"),
            part(&self.unknown, "not known to be harmless"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ")
    }
}

/// Takes out the payload of every entry that identifies the machine or may
/// do so (see the module documentation) and returns the keys it did that to.
pub fn redact(entries: &mut [RawSmcEntry], identifiers: &[Identifier]) -> Blanked {
    let mut blanked = Blanked::default();
    for entry in entries {
        let listed = SERIAL_KEYS.contains(&entry.key.as_str());
        if listed || identifiers.iter().any(|id| id.is_in(entry.payload())) {
            blanked.identifying.push(entry.key.clone());
        } else if may_identify(entry) {
            blanked.unknown.push(entry.key.clone());
        } else {
            continue;
        }
        entry.redact();
    }
    blanked
}

/// Writes one line per SMC key, in the format of `iSMC raw`, and returns how
/// many were written.
pub fn write_smc_entries(out: &mut impl Write, entries: &[RawSmcEntry]) -> std::io::Result<usize> {
    for e in entries {
        let hex = e.bytes_hex();
        let decoded = e.decoded();
        if decoded.is_empty() {
            writeln!(out, "  {}  [{:<4}]  (bytes {})", e.key, e.data_type, hex)?;
        } else {
            writeln!(
                out,
                "  {}  [{:<4}]  {} (bytes {})",
                e.key, e.data_type, decoded, hex
            )?;
        }
    }
    out.flush()?;
    Ok(entries.len())
}

/// `<model identifier>-<chip>-macOS-<version>` of this machine, such as
/// `Mac17,7-M5-Max-macOS-27.0.1`: the name of its directory in `dumps/`.
/// None of the three parts identifies one machine.
pub fn machine_label() -> String {
    let read = |name| topology::sysctl_string(name).unwrap_or_default();
    label_from(
        &read("hw.model"),
        &read("machdep.cpu.brand_string"),
        &read("kern.osproductversion"),
    )
}

fn label_from(model: &str, chip: &str, os: &str) -> String {
    let part = |text: &str| -> String {
        let cleaned: String = text
            .trim()
            .chars()
            .map(|c| {
                if c.is_whitespace() || c == '/' {
                    '-'
                } else {
                    c
                }
            })
            .collect();
        if cleaned.is_empty() {
            "unknown".into()
        } else {
            cleaned
        }
    };
    let chip = chip.trim();
    let chip = chip.strip_prefix("Apple ").unwrap_or(chip);
    format!("{}-{}-macOS-{}", part(model), part(chip), part(os))
}

/// What [`write_report`] wrote.
#[derive(Debug)]
pub struct Report {
    /// The directory of this machine, inside the one that was asked for.
    pub dir: PathBuf,
    pub channels: usize,
    pub smc_keys: usize,
    pub blanked: Blanked,
    /// The identifiers of the machine that the result was searched for, by
    /// what they are.
    pub identifiers: Vec<&'static str>,
}

/// What the identifiers are, each kind once.
fn kinds(identifiers: &[Identifier]) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = identifiers.iter().map(|id| id.what).collect();
    kinds.dedup();
    kinds
}

/// Writes the dumps of this machine to `parent/<machine_label>/`:
/// `ioreport.txt` (what `--dump` prints) and `smc.txt` (what `--dump-smc`
/// prints, redacted).
///
/// Both texts are searched for the machine's identifiers before anything is
/// written; if one is found the report fails and writes nothing.
pub fn write_report(parent: &Path) -> Result<Report> {
    let identifiers = machine_identifiers();

    let ior = crate::ioreport::IOReportSampler::new().context("IOReport is not available")?;
    let mut ioreport = Vec::new();
    let channels = ior.write_channels(&mut ioreport)?;
    if channels == 0 {
        bail!("IOReport: no channels to dump");
    }

    let mut smc = crate::smc::SmcConnection::open().context("the SMC cannot be opened")?;
    let mut entries = smc.dump_all();
    if entries.is_empty() {
        bail!("SMC: no keys returned (the kernel may have refused the enumeration)");
    }
    let blanked = redact(&mut entries, &identifiers);
    let mut smc_text = Vec::new();
    let smc_keys = write_smc_entries(&mut smc_text, &entries)?;

    for (name, text) in [("ioreport.txt", &ioreport), ("smc.txt", &smc_text)] {
        ensure_anonymous(name, text, &identifiers)?;
    }

    let dir = parent.join(machine_label());
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    for (name, text) in [("ioreport.txt", &ioreport), ("smc.txt", &smc_text)] {
        let path = dir.join(name);
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(Report {
        dir,
        channels,
        smc_keys,
        blanked,
        identifiers: kinds(&identifiers),
    })
}

/// Fails if the finished dump `text` holds an identifier of the machine.
pub fn ensure_anonymous(name: &str, text: &[u8], identifiers: &[Identifier]) -> Result<()> {
    if let Some(found) = find_identifier(&String::from_utf8_lossy(text), identifiers) {
        bail!(
            "{name} would contain {found} of this Mac; nothing was written. \
             Please report this (without the value) at \
             https://github.com/k06a/macpow/issues"
        );
    }
    Ok(())
}

/// The first identifier found in `text`, by what it is.
pub fn find_identifier(text: &str, identifiers: &[Identifier]) -> Option<&'static str> {
    identifiers
        .iter()
        .find(|id| id.is_in_text(text))
        .map(|id| id.what)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, data_type: &str, payload: &[u8]) -> RawSmcEntry {
        let mut bytes = [0u8; 32];
        bytes[..payload.len()].copy_from_slice(payload);
        RawSmcEntry {
            key: key.into(),
            data_type: data_type.into(),
            data_size: payload.len() as u32,
            bytes,
            redacted: false,
        }
    }

    fn dump(entries: &[RawSmcEntry]) -> String {
        let mut out = Vec::new();
        write_smc_entries(&mut out, entries).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn listed_keys_and_keys_holding_an_identifier_are_blanked() {
        let serial = Identifier::new("the serial number", "QX7K2M9PLD").unwrap();
        let uuid =
            Identifier::new("the hardware UUID", vec![0xde, 0xad, 0xbe, 0xef, 1, 2]).unwrap();
        let mut entries = [
            entry("B0CT", "ui16", &[0xf1, 0x00]),
            // Listed: blanked whatever it holds.
            entry("BMSN", "ch8*", b"F5D00000001\0"),
            entry("D4is", "ch8*", b"C0000000001\0"),
            // Not listed, but it holds the serial number inside other bytes.
            entry("zSNx", "ch8*", b"\0\0QX7K2M9PLD\0"),
            // The same in lower case, and the UUID bytes back to front.
            entry("zSNl", "ch8*", b"qx7k2m9pld"),
            entry("zUID", "hex_", &[9, 2, 1, 0xef, 0xbe, 0xad, 0xde, 9]),
            // A part of an identifier is not the identifier.
            entry("zPRT", "ch8*", b"QX7K2"),
            entry("PSTR", "flt ", &[0x00, 0x00, 0x20, 0x41]),
        ];
        let blanked = redact(&mut entries, &[serial.clone(), uuid.clone()]);
        assert_eq!(
            blanked.identifying,
            ["BMSN", "D4is", "zSNx", "zSNl", "zUID"]
        );
        assert!(blanked.unknown.is_empty(), "{blanked:?}");

        let text = dump(&entries);
        assert_eq!(
            text,
            "  B0CT  [ui16]  241 (bytes f1 00)\n\
             \x20 BMSN  [ch8*]  (bytes xx xx xx xx xx xx xx xx xx xx xx xx)\n\
             \x20 D4is  [ch8*]  (bytes xx xx xx xx xx xx xx xx xx xx xx xx)\n\
             \x20 zSNx  [ch8*]  (bytes xx xx xx xx xx xx xx xx xx xx xx xx xx)\n\
             \x20 zSNl  [ch8*]  (bytes xx xx xx xx xx xx xx xx xx xx)\n\
             \x20 zUID  [hex_]  (bytes xx xx xx xx xx xx xx xx)\n\
             \x20 zPRT  [ch8*]  (bytes 51 58 37 4b 32)\n\
             \x20 PSTR  [flt ]  10 (bytes 00 00 20 41)\n"
        );
        // The bytes are gone from the entries, not only from the print.
        assert!(entries
            .iter()
            .filter(|e| e.redacted)
            .all(|e| e.bytes == [0; 32]));
        assert_eq!(find_identifier(&text, &[serial, uuid]), None);
    }

    #[test]
    fn a_payload_nobody_has_looked_at_is_blanked() {
        let mut entries = [
            // A serial number under a key of a future model, as text, as a
            // number, and on a port no Mac had so far.
            entry("zNEW", "ch8*", b"C0000000001\0"),
            entry("NEWI", "ui64", &[1, 2, 3, 4, 5, 6, 7, 8]),
            entry("D5is", "ch8*", b"C0000000001\0"),
            // Looked at, on whichever port.
            entry("D4in", "ch8*", b"70W USB-C Power Adapter \0"),
            entry("D5in", "ch8*", b"70W USB-C Power Adapter \0"),
            // Nothing in it, too short, or a measurement.
            entry("zEMP", "hex_", &[0; 16]),
            entry("zFFF", "hex_", &[0xff; 16]),
            entry("zSHT", "ui32", &[1, 2, 3, 4]),
            entry("zMEA", "ioft", &[1, 2, 3, 4, 5, 6, 7, 8]),
        ];
        let blanked = redact(&mut entries, &[]);
        assert_eq!(blanked.unknown, ["zNEW", "NEWI", "D5is"]);
        assert!(blanked.identifying.is_empty(), "{blanked:?}");
        assert_eq!(
            blanked.summary(),
            "zNEW, NEWI, D5is (not known to be harmless)"
        );
    }

    #[test]
    fn mac_addresses_are_read_from_the_list_of_hardware_ports() {
        let ports = "\nHardware Port: Wi-Fi\nDevice: en0\nEthernet Address: 02:1a:2b:3c:4d:5e\n\
                     \nHardware Port: Bridge\nDevice: bridge0\nEthernet Address: 02:00:00:00:00:01\n\
                     \nHardware Port: X\nDevice: x0\nEthernet Address: N/A\n";
        let ids = mac_identifiers(ports);
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert_eq!(kinds(&ids), ["a MAC address"]);
        let found = Some("a MAC address");
        assert_eq!(find_identifier("(bytes 00 02 1a 2b 3c 4d 5e)", &ids), found);
        assert_eq!(find_identifier("(bytes 5e 4d 3c 2b 1a 02)", &ids), found);
        assert_eq!(find_identifier("en0 02:1A:2B:3C:4D:5E", &ids), found);
        assert_eq!(find_identifier("(bytes 02 00 00 00 00 01)", &ids), None);
    }

    /// The dumps kept in the repository hold nothing that this version would
    /// blank: they may come from an older one, or be put together by hand.
    #[test]
    fn the_dumps_in_the_repository_are_anonymous() {
        let dumps = Path::new(env!("CARGO_MANIFEST_DIR")).join("dumps");
        let Ok(machines) = std::fs::read_dir(&dumps) else {
            // (The published crate comes without them.)
            return;
        };
        let mut checked = 0;
        for machine in machines {
            let path = machine.unwrap().path().join("smc.txt");
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines() {
                // `  KEY_  [type]  value (bytes 00 11 ...)`
                let bytes = line.rsplit_once("(bytes ").expect(line).1;
                let bytes = bytes.trim_end_matches(')');
                if bytes.is_empty() || bytes.contains("xx") {
                    continue;
                }
                let payload: Vec<u8> = bytes
                    .split(' ')
                    .map(|b| u8::from_str_radix(b, 16).expect(line))
                    .collect();
                let read = entry(&line[2..6], &line[9..13], &payload);
                let empty = payload.iter().all(|b| *b == 0);
                assert!(
                    !may_identify(&read) && (empty || !SERIAL_KEYS.contains(&read.key.as_str())),
                    "{}: {} has to be blanked",
                    path.display(),
                    read.key
                );
                checked += 1;
            }
        }
        assert!(checked > 1000, "only {checked} keys in {}", dumps.display());
    }

    #[test]
    fn an_identifier_is_found_in_a_dump_written_out_or_as_hex() {
        let serial = Identifier::new("the serial number", "QX7K2M9PLD").unwrap();
        let ids = [serial];
        let found = Some("the serial number");
        assert_eq!(find_identifier("serial QX7K2M9PLD here", &ids), found);
        assert_eq!(find_identifier("serial qx7k2m9pld here", &ids), found);
        // As `smc.txt` prints the bytes of a text key, and back to front.
        let hex = "(bytes 00 51 58 37 4b 32 4d 39 50 4c 44 00)";
        assert_eq!(find_identifier(hex, &ids), found);
        let reversed = "(bytes 44 4c 50 39 4d 32 4b 37 58 51)";
        assert_eq!(find_identifier(reversed, &ids), found);
        // Not: other bytes, the same digits split differently, a part.
        assert_eq!(
            find_identifier("(bytes 51 58 37 4b 32 4d 39 50 4c 45)", &ids),
            None
        );
        assert_eq!(find_identifier("QX7K2M9PL", &ids), None);
        assert_eq!(find_identifier("", &ids), None);
    }

    #[test]
    fn values_too_short_to_search_for_are_no_identifiers() {
        assert!(Identifier::new("x", "12345").is_none());
        assert!(Identifier::new("x", "").is_none());
        assert!(Identifier::new("x", "123456").is_some());
    }

    #[test]
    fn a_uuid_is_also_searched_for_as_its_bytes() {
        let bytes = uuid_bytes("00112233-4455-6677-8899-AABBCCDDEEFF").unwrap();
        assert_eq!(bytes.len(), 16);
        assert_eq!(&bytes[..4], &[0x00, 0x11, 0x22, 0x33]);
        assert_eq!(bytes[15], 0xff);
        assert_eq!(uuid_bytes("not-a-uuid"), None);
        assert_eq!(uuid_bytes("0011223344556677889900112233445G"), None);
    }

    #[test]
    fn the_machine_label_names_model_chip_and_system() {
        assert_eq!(
            label_from("Mac17,7", "Apple M5 Max", "27.0.1"),
            "Mac17,7-M5-Max-macOS-27.0.1"
        );
        assert_eq!(
            label_from("MacBookPro18,3\n", " Apple M1 Pro ", "15.6"),
            "MacBookPro18,3-M1-Pro-macOS-15.6"
        );
        // Nothing in it can leave the directory it is joined to.
        assert_eq!(label_from("../x", "a/b", ""), "..-x-a-b-macOS-unknown");
    }

    #[test]
    fn this_machines_label_is_a_plain_name_that_identifies_no_one() {
        // (Which identifiers there are depends on the machine: a virtual
        // one may have no serial number, a desktop has no battery.)
        let ids = machine_identifiers();
        let label = machine_label();
        assert!(label.contains("-macOS-"), "{label}");
        assert!(!label.contains('/') && !label.contains(' '), "{label}");
        assert_eq!(find_identifier(&label, &ids), None);
    }
}
