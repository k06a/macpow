//! The `?` panel: what the selected row is, and where its numbers come from.
#![forbid(unsafe_code)]
//!
//! [`explain`] turns the row under the cursor into an [`Explanation`]: on
//! the left the facts about that row (for a process: everything the sampler
//! knows about it, not only the columns of the active tab), on the right
//! the documentation of those numbers: which sensor or counter each comes
//! from and how it is calculated.
//!
//! The texts here describe the code as it is. A source or a formula that
//! changes has to change here too; the constants are taken from where they
//! are defined so that the numbers at least cannot drift.

use super::format::{
    fmt_adaptive_power, fmt_count, fmt_signed_rate, fmt_wakeups_rate, fmt_wh, human_bytes,
    human_rate, PowerPrefix,
};
use super::tree::TreeRow;
use crate::metrics::{
    AUDIO_IDLE_W, BACKLIGHT_VOLTAGE_LCD_V, BACKLIGHT_VOLTAGE_V, BATTERY_DIM_FACTOR,
    BT_PERIPHERAL_W, MAX_DISPLAY_W, MAX_FAN_W, MAX_KEYBOARD_W, MAX_SPEAKER_W, SSD_IDLE_W,
    SSD_MAX_ACTIVE_W,
};
use crate::types::{Metrics, ProcessPower};
use std::collections::HashMap;

/// One line of the left column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    Heading(String),
    /// A name and its value.
    Pair(String, String),
    /// Running text, wrapped to the column.
    Text(String),
    Blank,
}

/// One block of the right column: a heading, an optional sentence or two,
/// and a list of terms with what each means.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub intro: String,
    pub entries: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Explanation {
    /// What the panel is about: the label of the row.
    pub title: String,
    /// Left: the selected row.
    pub facts: Vec<Fact>,
    /// Right: how its numbers are made, then the legend and the keys.
    pub sections: Vec<Section>,
}

/// What [`explain`] reads.
pub struct ExplainInput<'a> {
    /// The rows on screen, as the tree was last built.
    pub rows: &'a [TreeRow],
    pub cursor: usize,
    pub metrics: &'a Metrics,
    /// The live derivation of some rows (`SessionState::inspector_by_key`).
    pub inspector: &'a HashMap<&'static str, String>,
}

pub fn explain(input: &ExplainInput<'_>) -> Explanation {
    // (A separator line between sections is no row to explain; the cursor
    // does not stop on one.)
    let Some(row) = input.rows.get(input.cursor).filter(|row| !row.is_sep) else {
        return Explanation {
            title: "nothing selected".into(),
            facts: Vec::new(),
            sections: reference_sections(),
        };
    };
    let chain = ancestry(input.rows, row);
    let in_software = row.root_pid.is_some() || chain.iter().any(|r| is_software_key(r.key));
    let mut facts = row_facts(row);
    let details = row.key.and_then(|k| input.inspector.get(k));
    facts.extend(detail_facts(
        details.map_or("", String::as_str),
        in_software,
    ));

    let mut made = Section {
        heading: "How these numbers are made".into(),
        intro: kind_of(row).map_or("", Kind::meaning).into(),
        entries: Vec::new(),
    };
    if in_software {
        // (The full list where the sampler filled it in, else the top one.)
        let m = input.metrics;
        let processes: &[ProcessPower] = if m.process_candidates.is_empty() {
            &m.top_processes
        } else {
            &m.process_candidates
        };
        // The row itself, or the process it is a part of (its CPU, GPU,
        // host rows).
        let pid = chain.iter().find_map(|r| r.pid);
        let process = pid.and_then(|pid| processes.iter().find(|p| p.pid == pid));
        facts.push(Fact::Blank);
        if let Some(p) = process {
            facts.extend(process_facts(p, input.metrics));
        } else if let Some(root) = row.root_pid.filter(|_| !is_software_key(row.key)) {
            let members: Vec<&ProcessPower> = processes
                .iter()
                .filter(|p| p.group_root_pid == root)
                .collect();
            facts.extend(group_facts(&members, input.metrics));
        } else {
            facts.extend(all_processes_facts(processes, input.metrics));
        }
        made.entries = process_entries();
    } else {
        // The row's own topic first, then those of what it is a part of.
        let mut seen: Vec<&'static str> = Vec::new();
        for topic in chain.iter().filter_map(|r| r.key.and_then(topic_of)) {
            if !seen.contains(&topic) {
                seen.push(topic);
            }
        }
        made.entries = seen.into_iter().take(3).flat_map(topic_entries).collect();
    }
    let mut sections = Vec::new();
    if !made.intro.is_empty() || !made.entries.is_empty() {
        sections.push(made);
    }
    sections.extend(reference_sections());
    Explanation {
        title: row.label.trim().to_string(),
        facts,
        sections,
    }
}

/// The row and the rows it is nested in, innermost first.
fn ancestry<'a>(rows: &'a [TreeRow], row: &'a TreeRow) -> Vec<&'a TreeRow> {
    let mut chain = vec![row];
    let mut parent = row.parent;
    // (Bounded: a tree this deep would be a cycle.)
    while let (Some(key), true) = (parent, chain.len() < 12) {
        let Some(up) = rows.iter().find(|r| r.key == Some(key)) else {
            break;
        };
        chain.push(up);
        parent = up.parent;
    }
    chain
}

fn is_software_key(key: Option<&'static str>) -> bool {
    key.is_some_and(|k| k.starts_with("software") || k.starts_with("sw_"))
}

// ── The left column ──────────────────────────────────────────────────────────

/// (Trimmed: the formatters pad their numbers for the columns of the tree.)
fn pair(name: &str, value: impl Into<String>) -> Fact {
    Fact::Pair(name.into(), value.into().trim().to_string())
}

/// What the row shows on screen, column by column.
fn row_facts(row: &TreeRow) -> Vec<Fact> {
    let mut facts = vec![Fact::Heading("This row".into())];
    let mut add = |name: &str, value: &str| {
        let value = value.trim();
        if !value.is_empty() {
            facts.push(pair(name, value));
        }
    };
    add("Shows", &row.label);
    add("Now", &row.current);
    add("Session", &row.total);
    add("Share", &row.pct);
    add("Frequency", &row.freq);
    add("Temperature", &row.temp);
    if let Some(kind) = kind_of(row) {
        facts.push(pair("Kind", kind.short()));
    }
    facts
}

/// The row's one-line summary (what the chart's border shows for it), taken
/// apart into one line per item. For a process row the items that the
/// sections below show in full are left out.
fn detail_facts(summary: &str, in_software: bool) -> Vec<Fact> {
    const SHOWN_BELOW: [&str; 5] = ["Mem", "Pwr", "Disk", "Net", "Wake"];
    let parts: Vec<&str> = summary
        .split(" · ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let list = parts.len() > 1;
    let mut facts = Vec::new();
    for part in parts {
        let fact = match detail_pair(part).filter(|_| list) {
            Some((name, _)) if in_software && SHOWN_BELOW.contains(&name) => continue,
            Some((name, value)) => pair(name, value),
            None => Fact::Text(part.to_string()),
        };
        facts.push(fact);
    }
    if !facts.is_empty() {
        facts.splice(0..0, [Fact::Blank, Fact::Heading("Details".into())]);
    }
    facts
}

/// One item of a summary as a name and a value: `Lock: Sleep`,
/// `Mem 19.66 GB (+14.0 MB/s)`, `5V Rail 0.30W`. `None` for an item that is
/// a formula or begins with its number (`258 cycles`).
fn detail_pair(part: &str) -> Option<(&str, &str)> {
    if part.contains(" = ") {
        return None;
    }
    if let Some((name, value)) = part.split_once(": ") {
        return Some((name, value));
    }
    let numeric = |token: &str| {
        token
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || "≈≤+-−(".contains(c))
    };
    let tokens: Vec<&str> = part.split(' ').collect();
    // A name may begin with a number if a capitalised word follows it.
    let named = match tokens.as_slice() {
        [first, second, ..] if numeric(first) => {
            second.chars().next().is_some_and(char::is_uppercase)
        }
        [_, _, ..] => true,
        _ => false,
    };
    if !named {
        return None;
    }
    let value_at = tokens.iter().skip(1).position(|t| numeric(t))? + 1;
    let split = tokens[..value_at]
        .iter()
        .map(|t| t.len() + 1)
        .sum::<usize>();
    Some((part[..split - 1].trim(), part[split..].trim()))
}

fn watts(w: f32) -> String {
    format!("≈{}", fmt_adaptive_power(w).trim())
}

/// Millijoules as the watt-hours the tree prints.
fn energy(mj: f64) -> String {
    format!("≈{}", fmt_wh(mj / 3_600_000.0).trim())
}

fn tier_names(m: &Metrics) -> (String, String) {
    let name = |index: usize, fallback: &str| {
        m.cpu_tier_names
            .get(index)
            .filter(|n| !n.is_empty())
            .cloned()
            .unwrap_or_else(|| fallback.into())
    };
    (name(0, "Efficiency"), name(1, "Performance"))
}

/// What one process, or several together, use.
#[derive(Default)]
struct Usage {
    power_w: f32,
    cpu_w: f32,
    high_w: f32,
    low_w: f32,
    gpu_w: f32,
    dram_w: f32,
    ssd_w: f32,
    energy_mj: f64,
    cpu_mj: f64,
    high_mj: f64,
    low_mj: f64,
    gpu_mj: f64,
    dram_mj: f64,
    ssd_mj: f64,
    cpu_ns: u64,
    mem_bytes: u64,
    mem_delta_bps: f64,
    pageins: u64,
    disk_read_bps: f64,
    disk_write_bps: f64,
    disk_read_bytes: u64,
    disk_write_bytes: u64,
    net_rx_bps: f64,
    net_tx_bps: f64,
    net_rx_bytes: u64,
    net_tx_bytes: u64,
    wakeups_per_sec: f64,
    wakeups: u64,
    pkg_wakeups_per_sec: f64,
    pkg_wakeups: u64,
}

impl Usage {
    fn of<'a>(processes: impl IntoIterator<Item = &'a ProcessPower>) -> Self {
        let mut u = Self::default();
        for p in processes {
            u.power_w += p.power_w;
            u.cpu_w += p.cpu_power_w;
            u.high_w += p.pcpu_power_w;
            u.low_w += p.ecpu_power_w;
            u.gpu_w += p.gpu_power_w;
            u.dram_w += p.dram_power_w;
            u.ssd_w += p.ssd_power_w;
            u.energy_mj += p.energy_mj;
            u.cpu_mj += p.cpu_energy_mj;
            u.high_mj += p.pcpu_energy_mj;
            u.low_mj += p.ecpu_energy_mj;
            u.gpu_mj += p.gpu_energy_mj;
            u.dram_mj += p.dram_energy_mj;
            u.ssd_mj += p.ssd_energy_mj;
            u.cpu_ns += p.session_cpu_ns;
            // (What an exited process held is no longer held.)
            if p.alive {
                u.mem_bytes += p.phys_mem_bytes;
            }
            u.mem_delta_bps += p.mem_delta_bps;
            u.pageins += p.session_pageins;
            u.disk_read_bps += p.disk_read_bps;
            u.disk_write_bps += p.disk_write_bps;
            u.disk_read_bytes += p.session_disk_read_bytes;
            u.disk_write_bytes += p.session_disk_write_bytes;
            u.net_rx_bps += p.net_rx_bps;
            u.net_tx_bps += p.net_tx_bps;
            u.net_rx_bytes += p.session_net_rx_bytes;
            u.net_tx_bytes += p.session_net_tx_bytes;
            u.wakeups_per_sec += p.wakeups_per_sec;
            u.wakeups += p.session_wakeups;
            u.pkg_wakeups_per_sec += p.pkg_wakeups_per_sec;
            u.pkg_wakeups += p.session_pkg_wakeups;
        }
        u
    }

    /// The same sections for a process and for a group, so that the right
    /// column's list reads against either. `extra_memory` and `hosts` are
    /// what only a single process has.
    fn facts(&self, m: &Metrics, extra_memory: Vec<Fact>, hosts: Vec<Fact>) -> Vec<Fact> {
        let (low, high) = tier_names(m);
        let rate_and_total =
            |rate: String, total: String| format!("{} · {} in all", rate.trim(), total.trim());
        let io = |bps: f64, bytes: u64| rate_and_total(human_rate(bps), human_bytes(bytes as f64));
        let woke = |rate: f64, count: u64| rate_and_total(fmt_wakeups_rate(rate), fmt_count(count));
        let mut facts = vec![
            Fact::Heading("Power now".into()),
            pair("Total", watts(self.power_w)),
            pair("CPU", watts(self.cpu_w)),
            pair(&format!("  {high}"), watts(self.high_w)),
            pair(&format!("  {low}"), watts(self.low_w)),
            pair("GPU", watts(self.gpu_w)),
            pair("DRAM", watts(self.dram_w)),
            pair("SSD", watts(self.ssd_w)),
            Fact::Blank,
            Fact::Heading("Energy this session".into()),
            pair("Total", energy(self.energy_mj)),
            pair("CPU", energy(self.cpu_mj)),
            pair(&format!("  {high}"), energy(self.high_mj)),
            pair(&format!("  {low}"), energy(self.low_mj)),
            pair("GPU", energy(self.gpu_mj)),
            pair("DRAM", energy(self.dram_mj)),
            pair("SSD", energy(self.ssd_mj)),
            pair("CPU time", format!("{:.2} s", self.cpu_ns as f64 / 1e9)),
            Fact::Blank,
            Fact::Heading("Memory".into()),
            pair("Footprint", human_bytes(self.mem_bytes as f64)),
        ];
        facts.extend(extra_memory);
        facts.extend([
            pair("Change", fmt_signed_rate(self.mem_delta_bps)),
            pair("Page-ins", fmt_count(self.pageins)),
            Fact::Blank,
            Fact::Heading("Disk".into()),
            pair("Read", io(self.disk_read_bps, self.disk_read_bytes)),
            pair("Written", io(self.disk_write_bps, self.disk_write_bytes)),
            Fact::Blank,
            Fact::Heading("Network".into()),
            pair("Down", io(self.net_rx_bps, self.net_rx_bytes)),
            pair("Up", io(self.net_tx_bps, self.net_tx_bytes)),
        ]);
        facts.extend(hosts);
        facts.extend([
            Fact::Blank,
            Fact::Heading("Wakeups".into()),
            pair("CPU", woke(self.wakeups_per_sec, self.wakeups)),
            pair("Package", woke(self.pkg_wakeups_per_sec, self.pkg_wakeups)),
        ]);
        facts
    }
}

/// Everything known about one process.
fn process_facts(p: &ProcessPower, m: &Metrics) -> Vec<Fact> {
    let mut facts = vec![Fact::Heading("Process".into())];
    facts.push(pair("Name", p.name.as_str()));
    facts.push(pair(
        "PID",
        if p.alive {
            p.pid.to_string()
        } else {
            format!("{} (exited)", p.pid)
        },
    ));
    if p.ppid > 0 {
        facts.push(pair("Parent PID", p.ppid.to_string()));
    }
    if !p.group_root_name.is_empty() && p.group_root_pid != p.pid {
        facts.push(pair("Part of", p.group_root_name.as_str()));
    }
    if !p.context.is_empty() {
        facts.push(pair("Role", p.context.as_str()));
    }
    if p.window_count > 0 {
        let title = if p.window_title.is_empty() {
            p.gui_app_name.clone()
        } else {
            p.window_title.clone()
        };
        facts.push(pair("Windows", format!("{} · {title}", p.window_count)));
    }
    facts.push(Fact::Blank);
    let peak = vec![pair("Peak", human_bytes(p.peak_mem_bytes as f64))];
    let hosts = p
        .net_endpoints
        .iter()
        .take(4)
        .map(|e| {
            let bytes = e.session_rx_bytes + e.session_tx_bytes;
            pair(&format!("  ⇄ {}", e.host), human_bytes(bytes as f64))
        })
        .collect();
    facts.extend(Usage::of([p]).facts(m, peak, hosts));
    facts
}

/// The sums over the processes of one application.
fn group_facts(members: &[&ProcessPower], m: &Metrics) -> Vec<Fact> {
    let alive = members.iter().filter(|p| p.alive).count();
    let mut facts = vec![
        Fact::Heading("Group of processes".into()),
        pair("Processes", format!("{} ({alive} running)", members.len())),
        pair("One process", "open the group: →"),
        Fact::Blank,
    ];
    facts.extend(Usage::of(members.iter().copied()).facts(m, Vec::new(), Vec::new()));
    facts
}

/// The Software header row: all processes together.
fn all_processes_facts(processes: &[ProcessPower], m: &Metrics) -> Vec<Fact> {
    let mut facts = vec![
        Fact::Heading("All processes".into()),
        pair("Tracked", processes.len().to_string()),
    ];
    if m.unreadable_process_count > 0 {
        facts.push(pair(
            "Not readable",
            format!("{} (other users'; needs sudo)", m.unreadable_process_count),
        ));
    }
    facts.push(Fact::Blank);
    facts.extend(Usage::of(processes).facts(m, Vec::new(), Vec::new()));
    facts
}

// ── Measured, estimated, bound ───────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Measured,
    Estimated,
    Bound,
    Unavailable,
}

impl Kind {
    fn short(self) -> &'static str {
        match self {
            Kind::Measured => "measured",
            Kind::Estimated => "≈ estimated",
            Kind::Bound => "≤ upper bound",
            Kind::Unavailable => "n/a: no source",
        }
    }

    fn meaning(self) -> &'static str {
        match self {
            Kind::Measured => {
                "This row is measured: a sensor or a hardware counter reports it, and macpow \
                 only converts the unit."
            }
            Kind::Estimated => {
                "This row is an estimate (≈): a model, or a share of something measured, \
                 divided by a rule."
            }
            Kind::Bound => {
                "This row is an upper bound (≤): the most it may draw by its own declaration. \
                 It is never subtracted from anything."
            }
            Kind::Unavailable => {
                "This Mac or this macOS gives no source for the value. It is unknown, not \
                 zero, and nothing stands in for it."
            }
        }
    }
}

/// How the power figure of a row is known. `None` for a row that shows no
/// power of its own (a rate, a temperature, a heading).
fn kind_of(row: &TreeRow) -> Option<Kind> {
    if row.current.contains("n/a") {
        return Some(Kind::Unavailable);
    }
    Some(match row.power_prefix? {
        PowerPrefix::Exact => Kind::Measured,
        PowerPrefix::Estimated => Kind::Estimated,
        PowerPrefix::MaxBound => Kind::Bound,
    })
}

fn entries(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|&(term, text)| (term.into(), text.into()))
        .collect()
}

// ── Processes ────────────────────────────────────────────────────────────────

/// How each number of a process (the names of the left column) is made.
fn process_entries() -> Vec<(String, String)> {
    entries(&[
        (
            "Power now",
            "energy charged in the last 5 s ÷ 5 s (the a key smooths further). No sensor \
             measures one process: every part is a share of what is measured for the chip",
        ),
        (
            "CPU",
            "measured CPU power × the process's share of the kernel's per-process energy \
             counters (ri_energy_nj; CPU time where they stand still). All processes add up \
             to the measured CPU power",
        ),
        (
            "Core tiers",
            "the CPU share split by the kernel's counter for the fast cores (ri_penergy_nj)",
        ),
        (
            "GPU",
            "measured GPU power × share of the GPU time used since the last sample \
             (accumulatedGPUTime of the process's Metal clients)",
        ),
        (
            "DRAM",
            "measured memory power × share of the memory in use (physical footprint)",
        ),
        (
            "SSD",
            "storage power × share of the bytes read and written since the last sample; \
             while the disk is idle nobody is charged",
        ),
        (
            "Energy",
            "everything charged since macpow started, since the last reset (r), or since \
             the process started if that was later",
        ),
        (
            "CPU time",
            "user + system time of the process itself, same period",
        ),
        (
            "Footprint",
            "physical footprint (ri_phys_footprint): Activity Monitor's Memory column",
        ),
        ("Peak", "highest footprint in the life of the process"),
        ("Change", "rate of the footprint over the last 3 s"),
        ("Page-ins", "pages read back in from disk (ri_pageins)"),
        (
            "Disk",
            "bytes the process itself read and wrote (ri_diskio_bytesread, \
             ri_diskio_byteswritten)",
        ),
        ("Network", "byte counters from nettop, refreshed every 2 s"),
        (
            "⇄ hosts",
            "remote ends of the sockets the process holds open; named through DNS unless \
             macpow runs with --no-dns",
        ),
        (
            "Wakeups CPU",
            "times the process woke a sleeping core (ri_interrupt_wkups: Activity \
             Monitor's Idle Wake Ups)",
        ),
        (
            "Package",
            "times that woke the whole chip from its deepest idle (ri_pkg_idle_wkups)",
        ),
        (
            "Kernel & root",
            "the row for what cannot be read without sudo: other users' processes get \
             their CPU share by busy CPU time, plus the memory no readable process holds",
        ),
        (
            "[dead]",
            "exited less than 30 s ago: draws nothing, keeps its session totals",
        ),
    ])
}

// ── Hardware ─────────────────────────────────────────────────────────────────

/// The topic a row key belongs to. Keys built at run time (cores, USB
/// devices, fans) are matched by how they begin.
fn topic_of(key: &'static str) -> Option<&'static str> {
    const TOPICS: &[(&str, &str)] = &[
        ("system", "system"),
        ("battery", "battery"),
        ("adapter", "adapter"),
        ("soc", "soc"),
        ("ecpu", "cpu"),
        ("pcpu", "cpu"),
        ("cpu", "cpu"),
        ("gpu_sram", "rails"),
        ("gpu", "gpu"),
        ("ane", "rails"),
        ("dram", "rails"),
        ("isp", "rails"),
        ("media", "rails"),
        ("fabric", "rails"),
        ("pcie", "rails"),
        ("display_soc", "rails"),
        ("display_ext", "rails"),
        ("vrm", "vrm"),
        ("display", "display"),
        ("backlight", "display"),
        ("keyboard", "keyboard"),
        ("audio", "audio"),
        ("ssd", "ssd"),
        ("disk_", "ssd"),
        ("wifi", "network"),
        ("eth", "network"),
        ("bluetooth", "bluetooth"),
        ("bt_", "bluetooth"),
        ("usb", "usb"),
        ("fan", "fans"),
        ("rail_5v", "rail_5v"),
        ("trackpad", "temperature"),
        ("tp_", "temperature"),
        ("rest_of_sys", "rest"),
        ("peripherals", "groups"),
        ("human_io", "groups"),
    ];
    TOPICS
        .iter()
        .find(|(prefix, _)| key.starts_with(prefix))
        .map(|&(_, topic)| topic)
}

/// How the numbers of one hardware topic are made: the source first, then
/// the model that stands in where the source is missing.
fn topic_entries(topic: &'static str) -> Vec<(String, String)> {
    let model = |text: String| ("Else (≈)".to_string(), text);
    match topic {
        "system" => entries(&[
            (
                "Whole Mac",
                "SMC sensor PSTR: the power going into the system board. Measured",
            ),
            (
                "Rows under it",
                "a breakdown of that number; Rest of System is what the breakdown leaves",
            ),
            ("Without PSTR", "the sum of the chip's own counters instead"),
        ]),
        "battery" => entries(&[
            (
                "Battery",
                "voltage × current from the battery's gauge; the direction (drain or \
                 charge) is the sign of the current, not whether a charger is plugged in",
            ),
            (
                "On battery (≈)",
                "the gauge publishes only every 15–60 s, so the live figure follows the \
                 system power: without a charger the battery supplies all of it",
            ),
            ("Session", "always summed from the gauge's own readings"),
        ]),
        "adapter" => entries(&[
            ("Adapter", "SMC sensor PDTR: the power the charger delivers"),
            (
                "PD modes",
                "the USB Power Delivery profiles the charger offers, and the one in use",
            ),
        ]),
        "soc" => entries(&[
            (
                "SoC",
                "the sum of the chip's parts below; each is an energy counter the chip \
                 keeps (IOReport), read twice: energy difference ÷ time",
            ),
            (
                "macOS 27+",
                "the usual counters (Energy Model) stand still for ordinary programs; the \
                 same energies are read from the AppleCLPC driver instead",
            ),
        ]),
        "cpu" => entries(&[
            ("CPU, clusters", "energy counters: difference ÷ time"),
            (
                "Cores",
                "a counter where macOS publishes one; else (≈) the cluster's power split by \
                 the time each core ran at each speed, weighted by voltage² × frequency",
            ),
            (
                "Cluster rest",
                "the cores add up to less than their cluster: it also powers shared cache \
                 and logic",
            ),
            (
                "Frequency",
                "average of the speeds the cores ran at, weighted by time",
            ),
        ]),
        "gpu" => entries(&[
            ("GPU", "its energy counter: difference ÷ time"),
            (
                "Utilisation",
                "the driver's own figures (device, renderer, tiler) from the IORegistry",
            ),
            (
                "Frequency",
                "time-weighted average of its performance states",
            ),
        ]),
        "rails" => entries(&[
            (
                "Chip parts",
                "ANE, DRAM, ISP, media engine, display engine, PCIe and fabric each have \
                 an energy counter of their own",
            ),
            (
                "n/a or merged",
                "where macOS gives no live counter the part shows n/a, or several are one \
                 row: the chip's total minus all that is counted separately",
            ),
        ]),
        "vrm" => entries(&[
            (
                "VRM / PMIC",
                "the loss of the regulators that make the chip's ~1 V: their measured input \
                 (SMC: PSVR, 3.8 V rail, PPMC, PPSC) − what the chip's counters say it used",
            ),
            (
                "Stages (≈)",
                "that loss divided among the regulators by the energy each took in",
            ),
            (
                "Not shown",
                "when not every part of the chip is counted: the loss cannot be told",
            ),
        ]),
        "display" => vec![
            (
                "Backlight".into(),
                "SMC sensor PBwo, PDBR or PBLR where this Mac has one. Measured".into(),
            ),
            model(format!(
                "the panel's live luminance as a fraction of its calibrated peak × the \
                 calibrated maximum backlight current × {BACKLIGHT_VOLTAGE_LCD_V} V, or \
                 {BACKLIGHT_VOLTAGE_V} V on an XDR panel (fitted to the system power of an M1 \
                 MacBook Air and an M4 MacBook Pro; rough on XDR, where the backlight also \
                 follows what is on the screen), × {BATTERY_DIM_FACTOR} on battery with \
                 \"Slightly dim the display\" on; without the panel level, the driver's \
                 backlight current (often stale) or brightness × {MAX_DISPLAY_W} W"
            )),
            (
                "Nits".into(),
                "the brightness setting × the peak of the active display preset".into(),
            ),
        ],
        "keyboard" => vec![
            (
                "Key backlight".into(),
                "its SMC rail where this Mac has one. Measured".into(),
            ),
            model(format!(
                "the backlight level (from the duty cycle of its driver) × {MAX_KEYBOARD_W} W"
            )),
        ],
        "audio" => vec![
            (
                "Speakers".into(),
                "the SMC amplifier rails where this Mac has them. Measured".into(),
            ),
            model(format!(
                "{AUDIO_IDLE_W} W while the output is open + volume² × {MAX_SPEAKER_W} W \
                 while something plays (known from the power assertions of audio apps)"
            )),
        ],
        "ssd" => vec![
            (
                "SSD".into(),
                "the flash memory's own supply rails (SMC; two banks, listed separately) \
                 where this Mac has them. Measured"
                    .into(),
            ),
            model(format!(
                "{SSD_IDLE_W} W idle, rising with the bytes read and written per second to \
                 {SSD_MAX_ACTIVE_W} W at 3 GB/s"
            )),
            (
                "Read, Write".into(),
                "the block driver's byte counters, as rates".into(),
            ),
        ],
        "network" => entries(&[
            ("Wi-Fi", "SMC sensor wiPm where this Mac has it. Measured"),
            (
                "Else (≈)",
                "from signal strength: 0.1 W at a strong signal up to 0.8 W at a weak one",
            ),
            ("Down, Up", "the interface's byte counters, as rates"),
            (
                "Ethernet",
                "the link speed the interface reports; it has no power figure",
            ),
        ]),
        "bluetooth" => vec![
            (
                "Bluetooth (≈)".into(),
                format!("no sensor: a placeholder of {BT_PERIPHERAL_W} W per connected device"),
            ),
            (
                "Battery %".into(),
                "the accessories' own reports, read every 10 s".into(),
            ),
        ],
        "usb" => entries(&[
            (
                "Device (≤)",
                "the most current the device told the Mac it may draw (its USB \
                 descriptor), as watts: a ceiling, not what it draws now",
            ),
            (
                "Ports total",
                "where the SMC measures the ports' output, that is a measurement",
            ),
        ]),
        "fans" => vec![
            (
                "Fans".into(),
                "voltage × current per fan where the SMC has those sensors. Measured".into(),
            ),
            model(format!(
                "{MAX_FAN_W} W × (speed ÷ maximum speed)³ for each fan"
            )),
        ],
        "rail_5v" => entries(&[
            (
                "5 V rail",
                "the SMC's reading of the supply for fans, keyboard backlight and port \
                 electronics",
            ),
            ("Other I/O", "that reading − fans − keyboard"),
        ]),
        "temperature" => entries(&[(
            "Temperature",
            "SMC sensors, read once a second; one that fails to read keeps its last value \
             for up to 10 s",
        )]),
        "rest" => entries(&[
            (
                "Rest (≈)",
                "the system's measured power − everything listed above it. No sensor",
            ),
            (
                "What it holds",
                "what has no sensor of its own (main converter loss, always-on parts) and \
                 the error of every estimate above; it moves when one of them is off",
            ),
        ]),
        "groups" => entries(&[(
            "Heading row",
            "the sum of the rows under it, and only as exact as they are",
        )]),
        _ => Vec::new(),
    }
}

// ── The legend and the keys ──────────────────────────────────────────────────

/// What holds whatever row is selected: the signs, the columns, the keys.
fn reference_sections() -> Vec<Section> {
    let section = |heading: &str, list: &[(&str, &str)]| Section {
        heading: heading.into(),
        intro: String::new(),
        entries: entries(list),
    };
    vec![
        section(
            "Signs",
            &[
                ("0.123 W", "measured: a sensor or a hardware counter"),
                (
                    "≈0.123 W",
                    "estimated: a model, or a share of something measured",
                ),
                ("≤0.123 W", "upper bound a USB device declares"),
                ("n/a", "no source on this Mac or macOS; unknown, not zero"),
                ("❐", "owns a desktop window (w brings it forward)"),
                (
                    "[no-sleep]",
                    "holds a lock that keeps the Mac or its display awake",
                ),
                ("[dead]", "exited less than 30 s ago; its totals are kept"),
            ],
        ),
        section(
            "Columns",
            &[
                (
                    "Power, rate",
                    "now, averaged over the window the a key selects",
                ),
                (
                    "Energy, total",
                    "since macpow started or the last reset (r)",
                ),
                ("%", "share of its section's session total (Wh, RAM, I/O)"),
                ("swap / Warn", "swap rate / memory pressure"),
                ("Thermal: …", "the system's thermal throttling pressure"),
                ("MIE %", "the panel's backlight energy throttle"),
            ],
        ),
        section(
            "Keys: moving around",
            &[
                (
                    "↑ ↓  j k",
                    "move the cursor (also while this panel is open)",
                ),
                ("PgUp PgDn", "by 10 rows; in this panel: scroll it"),
                ("Home End", "first / last row"),
                ("← →  h l", "fold / unfold, or jump to parent / first child"),
                ("+  -", "expand all / collapse all"),
                ("Space  u", "pin the row's chart / unpin the newest"),
            ],
        ),
        section(
            "Keys: what is shown",
            &[
                ("Tab m 1-5", "tabs: Power · Memory · Disk · Net · Wakeups"),
                ("s", "sort: total → rate → name"),
                ("g", "applications as trees, or single processes"),
                ("z", "quiet: hide rows under 10 mW"),
                ("/", "filter Software by name, tag or PID"),
                ("a  i", "averaging 0 / 5 / 10 s; redraw rate"),
            ],
        ),
        section(
            "Keys: session and actions",
            &[
                ("p  r", "pause; reset totals and timer"),
                ("y", "copy a session report"),
                ("w", "bring the window of a ❐ row forward"),
                ("x", "ask the selected process to quit (SIGTERM)"),
                ("?  F1", "this panel"),
                ("q  Esc", "quit (Esc first clears a filter)"),
            ],
        ),
        section(
            "Keyboard layouts",
            &[
                ("Latin", "keys by the letter they type"),
                ("Other", "keys by their position on an ANSI keyboard"),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn row(key: &'static str, parent: Option<&'static str>, label: &str) -> TreeRow {
        TreeRow::pw(key, parent, "", label, 1.5, 0.25, Default::default())
    }

    fn explain_with(
        rows: &[TreeRow],
        cursor: usize,
        m: &Metrics,
        summaries: &[(&'static str, &str)],
    ) -> Explanation {
        let inspector = summaries
            .iter()
            .map(|&(key, text)| (key, text.to_string()))
            .collect();
        explain(&ExplainInput {
            rows,
            cursor,
            metrics: m,
            inspector: &inspector,
        })
    }

    fn explain_at(rows: &[TreeRow], cursor: usize, m: &Metrics) -> Explanation {
        explain_with(rows, cursor, m, &[])
    }

    fn headings(e: &Explanation) -> Vec<&str> {
        e.sections.iter().map(|s| s.heading.as_str()).collect()
    }

    /// The terms of the first section: how the numbers of the row are made.
    fn terms(e: &Explanation) -> Vec<&str> {
        e.sections[0]
            .entries
            .iter()
            .map(|(t, _)| t.as_str())
            .collect()
    }

    fn value_of<'a>(e: &'a Explanation, name: &str) -> Option<&'a str> {
        e.facts.iter().find_map(|f| match f {
            Fact::Pair(n, v) if n == name => Some(v.as_str()),
            _ => None,
        })
    }

    /// The pairs under one heading of the left column.
    fn under<'a>(e: &'a Explanation, heading: &str) -> Vec<(&'a str, &'a str)> {
        e.facts
            .iter()
            .skip_while(|f| **f != Fact::Heading(heading.into()))
            .skip(1)
            .take_while(|f| !matches!(f, Fact::Heading(_)))
            .filter_map(|f| match f {
                Fact::Pair(n, v) => Some((n.as_str(), v.as_str())),
                _ => None,
            })
            .collect()
    }

    const REFERENCE: [&str; 6] = [
        "Signs",
        "Columns",
        "Keys: moving around",
        "Keys: what is shown",
        "Keys: session and actions",
        "Keyboard layouts",
    ];

    #[test]
    fn a_hardware_row_is_explained_with_what_it_is_a_part_of() {
        let rows = [
            row("system", None, "MacBook Pro"),
            row("soc", Some("system"), "SoC"),
            row("cpu", Some("soc"), "CPU"),
            row("ecpu0_3", Some("cpu"), "Core 3"),
        ];
        let e = explain_at(&rows, 3, &Metrics::default());
        assert_eq!(e.title, "Core 3");
        assert_eq!(value_of(&e, "Shows"), Some("Core 3"));
        assert_eq!(value_of(&e, "Kind"), Some("measured"));
        // First how this row's numbers are made, then the legend and the
        // keys, the same for every row.
        assert_eq!(headings(&e)[0], "How these numbers are made");
        assert_eq!(headings(&e)[1..], REFERENCE);
        assert!(e.sections[0].intro.starts_with("This row is measured"));
        // Its own topic, then the chip's, then the whole Mac's. The core
        // and its cluster share one topic.
        assert_eq!(
            terms(&e),
            [
                "CPU, clusters",
                "Cores",
                "Cluster rest",
                "Frequency",
                "SoC",
                "macOS 27+",
                "Whole Mac",
                "Rows under it",
                "Without PSTR",
            ]
        );
    }

    #[test]
    fn the_kind_of_a_number_follows_the_row() {
        let rest = || {
            TreeRow::pw_est(
                "rest_of_sys",
                Some("system"),
                "",
                "Rest of System",
                1.0,
                0.1,
                Default::default(),
            )
        };
        let rows = [row("system", None, "Mac"), rest()];
        let e = explain_at(&rows, 1, &Metrics::default());
        assert_eq!(value_of(&e, "Kind"), Some("≈ estimated"));
        assert!(e.sections[0]
            .intro
            .starts_with("This row is an estimate (≈)"));
        assert_eq!(terms(&e)[0], "Rest (≈)");

        let rows = [row("system", None, "Mac"), rest().power_unavailable()];
        let e = explain_at(&rows, 1, &Metrics::default());
        assert_eq!(value_of(&e, "Kind"), Some("n/a: no source"));
        assert!(e.sections[0].intro.contains("unknown, not zero"));

        let bound = TreeRow::pw_max("usb_dev", None, "", "Hub", 2.5, 0.0, Default::default());
        let e = explain_at(&[bound], 0, &Metrics::default());
        assert_eq!(value_of(&e, "Kind"), Some("≤ upper bound"));
        assert_eq!(terms(&e)[0], "Device (≤)");
    }

    fn process(pid: i32, name: &str, root: i32) -> ProcessPower {
        ProcessPower {
            pid,
            name: name.into(),
            alive: true,
            ppid: root,
            group_root_pid: root,
            group_root_name: "Editor".into(),
            power_w: 3.0,
            cpu_power_w: 2.0,
            pcpu_power_w: 1.5,
            ecpu_power_w: 0.5,
            gpu_power_w: 0.75,
            dram_power_w: 0.25,
            energy_mj: 7_200_000.0,
            cpu_energy_mj: 3_600_000.0,
            session_cpu_ns: 12_340_000_000,
            phys_mem_bytes: 512 << 20,
            peak_mem_bytes: 768 << 20,
            session_net_rx_bytes: 1 << 20,
            session_wakeups: 1500,
            ..Default::default()
        }
    }

    fn software_rows() -> Vec<TreeRow> {
        let header = TreeRow::pw_est(
            "software",
            None,
            "",
            "Software",
            5.0,
            1.0,
            Default::default(),
        );
        let mut group = TreeRow::pw_est(
            "grp_editor",
            Some("software"),
            "",
            "Editor",
            4.0,
            0.5,
            Default::default(),
        );
        group.root_pid = Some(100);
        let mut proc_row = TreeRow::pw_est(
            "proc_101",
            Some("grp_editor"),
            "",
            "Editor Helper (GPU)",
            3.0,
            0.25,
            Default::default(),
        );
        proc_row.pid = Some(101);
        proc_row.root_pid = Some(100);
        let mut part = TreeRow::pw_est(
            "proc_101_gpu",
            Some("proc_101"),
            "",
            "GPU (Metal)",
            0.75,
            0.1,
            Default::default(),
        );
        part.root_pid = Some(100);
        vec![header, group, proc_row, part]
    }

    fn metrics_with_processes() -> Metrics {
        Metrics {
            process_candidates: Arc::new(vec![
                process(100, "Editor", 100),
                process(101, "Editor Helper (GPU)", 100),
                process(900, "unrelated", 900),
            ]),
            cpu_tier_names: vec!["Performance".into(), "Super".into()],
            unreadable_process_count: 7,
            ..Default::default()
        }
    }

    #[test]
    fn a_process_row_lists_everything_known_about_the_process() {
        let rows = software_rows();
        let m = metrics_with_processes();
        let e = explain_at(&rows, 2, &m);
        assert_eq!(e.title, "Editor Helper (GPU)");
        assert_eq!(value_of(&e, "PID"), Some("101"));
        assert_eq!(value_of(&e, "Part of"), Some("Editor"));
        assert_eq!(
            under(&e, "Power now"),
            [
                ("Total", "≈3.000 W"),
                ("CPU", "≈2.000 W"),
                ("  Super", "≈1.500 W"),
                ("  Performance", "≈500.0 mW"),
                ("GPU", "≈750.0 mW"),
                ("DRAM", "≈250.0 mW"),
                ("SSD", "≈0.0 mW"),
            ]
        );
        let energy = under(&e, "Energy this session");
        assert_eq!(energy[0], ("Total", "≈2.000 Wh"));
        assert_eq!(energy[7], ("CPU time", "12.34 s"));
        assert_eq!(
            under(&e, "Memory")[..2],
            [("Footprint", "512.0 MB"), ("Peak", "768.0 MB")]
        );
        // Every tab's numbers are there, whichever tab is open.
        for heading in ["Disk", "Network", "Wakeups"] {
            assert_eq!(under(&e, heading).len(), 2, "{heading}");
        }

        // The right column explains the same names the left one shows.
        assert_eq!(headings(&e)[0], "How these numbers are made");
        let terms = terms(&e);
        for name in [
            "Power now",
            "CPU",
            "GPU",
            "DRAM",
            "SSD",
            "CPU time",
            "Footprint",
        ] {
            assert!(terms.contains(&name), "{name} is not explained");
        }
        assert_eq!(headings(&e)[1..], REFERENCE);

        // A part of the process (its GPU row) is explained with the process.
        let part = explain_at(&rows, 3, &m);
        assert_eq!(part.title, "GPU (Metal)");
        assert_eq!(value_of(&part, "PID"), Some("101"));
    }

    #[test]
    fn a_group_row_shows_the_sums_of_its_processes_in_the_same_sections() {
        let rows = software_rows();
        let m = metrics_with_processes();
        let e = explain_at(&rows, 1, &m);
        assert_eq!(value_of(&e, "Processes"), Some("2 (2 running)"));
        assert_eq!(value_of(&e, "PID"), None);
        assert_eq!(
            under(&e, "Power now")[..2],
            [("Total", "≈6.000 W"), ("CPU", "≈4.000 W")]
        );
        assert_eq!(under(&e, "Energy this session")[0], ("Total", "≈4.000 Wh"));
        // The sum of what is held now; a peak is one process's own.
        assert_eq!(under(&e, "Memory")[0], ("Footprint", "1.00 GB"));
        assert!(under(&e, "Memory").iter().all(|(name, _)| *name != "Peak"));
        assert_eq!(under(&e, "Wakeups")[0].1, "0.0/s · 3.0k in all");
        assert_eq!(terms(&e)[0], "Power now");

        // The Software heading: all processes, and those that cannot be read.
        let all = explain_at(&rows, 0, &m);
        assert_eq!(value_of(&all, "Tracked"), Some("3"));
        assert_eq!(
            value_of(&all, "Not readable"),
            Some("7 (other users'; needs sudo)")
        );
        assert_eq!(under(&all, "Power now")[0], ("Total", "≈9.000 W"));
    }

    #[test]
    fn the_summary_of_a_row_is_taken_apart_into_one_line_per_item() {
        // A hardware row: every item is a line of its own.
        let rows = [row("ssd", None, "Storage")];
        let summary =
            "SMC 0.10W (B0 0.04W + B1 0.05W) · Read 0 B/s (16.0 KB) · Write 1.2 MB/s (5.7 MB)";
        let e = explain_with(&rows, 0, &Metrics::default(), &[("ssd", summary)]);
        assert_eq!(
            under(&e, "Details"),
            [
                ("SMC", "0.10W (B0 0.04W + B1 0.05W)"),
                ("Read", "0 B/s (16.0 KB)"),
                ("Write", "1.2 MB/s (5.7 MB)"),
            ]
        );

        // A formula stays whole, as text.
        let rows = [row("vrm", None, "VRM / PMIC")];
        let formula = "12.0W in − SoC 10.5W = 1.5W loss";
        let e = explain_with(&rows, 0, &Metrics::default(), &[("vrm", formula)]);
        assert!(e.facts.contains(&Fact::Text(formula.into())));
        assert!(under(&e, "Details").is_empty());

        // A process or a group: what the sections below show in full is
        // not repeated; what they do not show (a lock) is kept.
        let rows = software_rows();
        let summary = "Lock: Sleep · Mem 19.66 GB (+14.0 MB/s) · Pwr ≈2.435 W · Disk 4.3 KB/s \
                       (636.8 MB) · Net 0 B/s (193.1 MB) · Wake 1.6k/s (2.61M)";
        let m = metrics_with_processes();
        let e = explain_with(&rows, 1, &m, &[("grp_editor", summary)]);
        assert_eq!(under(&e, "Details"), [("Lock", "Sleep")]);
        assert!(!e.facts.iter().any(|f| matches!(f, Fact::Text(_))));
        let e = explain_with(&rows, 1, &m, &[("grp_editor", "Mem 1 GB · Pwr ≈1 W")]);
        assert!(!e.facts.contains(&Fact::Heading("Details".into())));
    }

    #[test]
    fn summary_items_are_split_into_name_and_value_where_they_have_both() {
        assert_eq!(detail_pair("Lock: Sleep"), Some(("Lock", "Sleep")));
        assert_eq!(detail_pair("Device 12%"), Some(("Device", "12%")));
        assert_eq!(
            detail_pair("Stage conversion loss ≈0.12W (95% eff)"),
            Some(("Stage conversion loss", "≈0.12W (95% eff)"))
        );
        assert_eq!(
            detail_pair("Noise -90 dBm (SNR 30 dB)"),
            Some(("Noise", "-90 dBm (SNR 30 dB)"))
        );
        assert_eq!(detail_pair("5V Rail 0.30W"), Some(("5V Rail", "0.30W")));
        // Items that begin with their number, formulas and plain words.
        for text in [
            "258 cycles",
            "20.0V × 5.00A",
            "3024×1964",
            "a − b = c",
            "Thermal",
        ] {
            assert_eq!(detail_pair(text), None, "{text}");
        }
    }

    #[test]
    fn every_topic_has_entries_and_no_cursor_is_no_panic() {
        for key in [
            "system",
            "battery",
            "adapter",
            "soc",
            "cpu",
            "ecpu1",
            "pcpu0_2",
            "gpu",
            "gpu_cores",
            "gpu_sram",
            "ane",
            "dram",
            "isp",
            "media",
            "fabric",
            "pcie",
            "display_soc",
            "vrm",
            "vrm_psvr",
            "display",
            "backlight",
            "keyboard",
            "audio",
            "ssd",
            "ssd_b0",
            "disk_read",
            "wifi",
            "wifi_up",
            "ethernet",
            "eth_down",
            "bluetooth",
            "usb",
            "usb_r.00100000",
            "fans",
            "rail_5v",
            "trackpad",
            "tp_module",
            "rest_of_sys",
            "peripherals",
            "human_io",
        ] {
            let topic = topic_of(key).unwrap_or_else(|| panic!("{key} has no topic"));
            let entries = topic_entries(topic);
            assert!(!entries.is_empty(), "{key}: topic {topic} has no text");
            for (term, text) in &entries {
                // A term fits its column; a meaning says something.
                assert!(term.chars().count() <= 14, "{topic}: term {term:?}");
                assert!(text.len() > 20, "{topic}: {term}");
            }
        }
        assert_eq!(topic_of("gpu_sram"), Some("rails"));
        assert_eq!(topic_of("gpu_tiler"), Some("gpu"));
        assert_eq!(topic_of("display_ext"), Some("rails"));
        assert_eq!(topic_of("something_else"), None);
        for section in reference_sections() {
            for (term, _) in &section.entries {
                assert!(term.chars().count() <= 14, "{}: {term:?}", section.heading);
            }
        }
        for (term, _) in process_entries() {
            assert!(term.chars().count() <= 14, "{term:?}");
        }

        let rows = [TreeRow::section(super::super::tree::SectionKind::Hardware)];
        for e in [
            explain_at(&[], 3, &Metrics::default()),
            explain_at(&rows, 0, &Metrics::default()),
        ] {
            assert_eq!(e.title, "nothing selected");
            assert_eq!(headings(&e), REFERENCE);
        }
    }
}
