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
    AUDIO_IDLE_W, BT_PERIPHERAL_W, MAX_DISPLAY_W, MAX_FAN_W, MAX_KEYBOARD_W, MAX_SPEAKER_W,
    SSD_IDLE_W, SSD_MAX_ACTIVE_W,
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

/// One block of the right column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Doc {
    pub heading: String,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Explanation {
    /// What the panel is about: the label of the row.
    pub title: String,
    pub facts: Vec<Fact>,
    pub docs: Vec<Doc>,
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
            docs: general_docs(),
        };
    };
    let chain = ancestry(input.rows, row);
    let mut facts = row_facts(row, input.inspector);
    let mut docs = Vec::new();
    if let Some(doc) = provenance_doc(row) {
        docs.push(doc);
    }

    let in_software = row.root_pid.is_some() || chain.iter().any(|r| is_software_key(r.key));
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
        if let Some(p) = process {
            facts.push(Fact::Blank);
            facts.extend(process_facts(p, input.metrics));
        } else if let Some(root) = row.root_pid.filter(|_| !is_software_key(row.key)) {
            let members: Vec<&ProcessPower> = processes
                .iter()
                .filter(|p| p.group_root_pid == root)
                .collect();
            if !members.is_empty() {
                facts.push(Fact::Blank);
                facts.extend(group_facts(&members));
            }
        } else {
            facts.push(Fact::Blank);
            facts.extend(all_processes_facts(input.metrics));
        }
        docs.extend(process_docs());
    } else {
        // The row's own topic first, then those of what it is a part of.
        let mut seen: Vec<&'static str> = Vec::new();
        for topic in chain.iter().filter_map(|r| r.key.and_then(topic_of)) {
            if !seen.contains(&topic) {
                seen.push(topic);
            }
        }
        docs.extend(seen.into_iter().take(3).flat_map(topic_docs));
    }
    docs.extend(general_docs());
    Explanation {
        title: row.label.trim().to_string(),
        facts,
        docs,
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
fn row_facts(row: &TreeRow, inspector: &HashMap<&'static str, String>) -> Vec<Fact> {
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
    if let Some(text) = row.key.and_then(|k| inspector.get(k)) {
        facts.push(Fact::Blank);
        facts.push(Fact::Text(text.clone()));
    }
    facts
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

/// Everything known about one process.
fn process_facts(p: &ProcessPower, m: &Metrics) -> Vec<Fact> {
    let (low, high) = tier_names(m);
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
    facts.push(Fact::Heading(format!("Power now  {}", watts(p.power_w))));
    facts.push(pair("CPU", watts(p.cpu_power_w)));
    facts.push(pair(&format!("  {high}"), watts(p.pcpu_power_w)));
    facts.push(pair(&format!("  {low}"), watts(p.ecpu_power_w)));
    facts.push(pair("GPU", watts(p.gpu_power_w)));
    facts.push(pair("DRAM", watts(p.dram_power_w)));
    facts.push(pair("SSD", watts(p.ssd_power_w)));

    facts.push(Fact::Blank);
    facts.push(Fact::Heading(format!(
        "Energy this session  {}",
        energy(p.energy_mj)
    )));
    facts.push(pair("CPU", energy(p.cpu_energy_mj)));
    facts.push(pair(&format!("  {high}"), energy(p.pcpu_energy_mj)));
    facts.push(pair(&format!("  {low}"), energy(p.ecpu_energy_mj)));
    facts.push(pair("GPU", energy(p.gpu_energy_mj)));
    facts.push(pair("DRAM", energy(p.dram_energy_mj)));
    facts.push(pair("SSD", energy(p.ssd_energy_mj)));
    facts.push(pair(
        "CPU time",
        format!("{:.2} s", p.session_cpu_ns as f64 / 1e9),
    ));

    facts.push(Fact::Blank);
    facts.push(Fact::Heading("Memory".into()));
    facts.push(pair("Footprint", human_bytes(p.phys_mem_bytes as f64)));
    facts.push(pair("Peak", human_bytes(p.peak_mem_bytes as f64)));
    facts.push(pair("Change", fmt_signed_rate(p.mem_delta_bps)));
    facts.push(pair("Page-ins", fmt_count(p.session_pageins)));

    facts.push(Fact::Blank);
    facts.push(Fact::Heading("Disk".into()));
    let io = |rate: f64, total: u64| {
        format!(
            "{} · {} in all",
            human_rate(rate).trim(),
            human_bytes(total as f64).trim()
        )
    };
    facts.push(pair("Read", io(p.disk_read_bps, p.session_disk_read_bytes)));
    facts.push(pair(
        "Written",
        io(p.disk_write_bps, p.session_disk_write_bytes),
    ));

    facts.push(Fact::Blank);
    facts.push(Fact::Heading("Network".into()));
    facts.push(pair("Down", io(p.net_rx_bps, p.session_net_rx_bytes)));
    facts.push(pair("Up", io(p.net_tx_bps, p.session_net_tx_bytes)));
    for endpoint in p.net_endpoints.iter().take(4) {
        let bytes = endpoint.session_rx_bytes + endpoint.session_tx_bytes;
        facts.push(pair(
            &format!("  ⇄ {}", endpoint.host),
            human_bytes(bytes as f64),
        ));
    }

    facts.push(Fact::Blank);
    facts.push(Fact::Heading("Wakeups".into()));
    let wakeups = |rate: f64, total: u64| {
        format!(
            "{} · {} in all",
            fmt_wakeups_rate(rate).trim(),
            fmt_count(total).trim()
        )
    };
    facts.push(pair("CPU", wakeups(p.wakeups_per_sec, p.session_wakeups)));
    facts.push(pair(
        "Package",
        wakeups(p.pkg_wakeups_per_sec, p.session_pkg_wakeups),
    ));
    facts
}

/// The sums over the processes of one application.
fn group_facts(members: &[&ProcessPower]) -> Vec<Fact> {
    let alive = members.iter().filter(|p| p.alive).count();
    let sum_w: f32 = members.iter().map(|p| p.power_w).sum();
    let sum_mj: f64 = members.iter().map(|p| p.energy_mj).sum();
    let live_bytes = |f: fn(&ProcessPower) -> u64| -> f64 {
        members
            .iter()
            .filter(|p| p.alive)
            .map(|p| f(p) as f64)
            .sum()
    };
    let total = |f: fn(&ProcessPower) -> u64| -> f64 { members.iter().map(|p| f(p) as f64).sum() };
    vec![
        Fact::Heading("Group of processes".into()),
        pair("Processes", format!("{} ({alive} running)", members.len())),
        pair("Power now", watts(sum_w)),
        pair("Energy", energy(sum_mj)),
        pair("Memory", human_bytes(live_bytes(|p| p.phys_mem_bytes))),
        pair(
            "Disk",
            human_bytes(total(|p| {
                p.session_disk_read_bytes + p.session_disk_write_bytes
            })),
        ),
        pair(
            "Network",
            human_bytes(total(|p| p.session_net_rx_bytes + p.session_net_tx_bytes)),
        ),
        Fact::Blank,
        Fact::Text(
            "A group is an application with its helper processes. Open it (→) and select \
             one process to see that process in full."
                .into(),
        ),
    ]
}

/// The Software header row: all processes together.
fn all_processes_facts(m: &Metrics) -> Vec<Fact> {
    let mut facts = vec![
        Fact::Heading("All processes".into()),
        pair("Tracked", m.process_candidates.len().to_string()),
        pair("Power now", watts(m.all_procs_power_w)),
        pair("Energy", energy(m.all_procs_energy_mj)),
        pair("Memory", human_bytes(m.all_procs_mem_bytes as f64)),
    ];
    if m.unreadable_process_count > 0 {
        facts.push(pair(
            "Not readable",
            format!("{} (other users'; needs sudo)", m.unreadable_process_count),
        ));
    }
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

fn doc(heading: &str, body: impl Into<String>) -> Doc {
    Doc {
        heading: heading.into(),
        body: body.into(),
    }
}

fn provenance_doc(row: &TreeRow) -> Option<Doc> {
    let body = match kind_of(row)? {
        Kind::Measured => {
            "A number without a sign in front is a reading: a sensor or a hardware counter \
             reported it, and macpow only converted the unit (an energy counter into watts: \
             the energy since the last sample, divided by the time between the two)."
        }
        Kind::Estimated => {
            "≈ marks an estimate. Either nothing measures this directly and the value comes \
             from a model (a brightness, a fan speed, a throughput turned into watts), or \
             it is a share of something measured, divided among several by a rule. The \
             sections below say which, and give the formula."
        }
        Kind::Bound => {
            "≤ marks an upper bound: the most this could be drawing by its own declaration. \
             What it really draws is not known, so it is never subtracted from anything."
        }
        Kind::Unavailable => {
            "n/a: this Mac, or this version of macOS, gives macpow no source for the value. \
             It is not zero; it is unknown. Nothing stands in for it."
        }
    };
    Some(doc("How this number is known", body))
}

// ── Processes ────────────────────────────────────────────────────────────────

fn process_docs() -> Vec<Doc> {
    vec![
        doc(
            "Power of a process",
            "No sensor measures one process. macpow divides what is measured for the whole \
             chip among the processes, part by part: CPU, GPU, memory, storage. Every part \
             is therefore an estimate (≈). \"Power now\" is the energy charged to the \
             process over the last 5 seconds, divided by that time; the a key adds further \
             smoothing.",
        ),
        doc(
            "CPU",
            "The kernel keeps an energy counter for every process (ri_energy_nj, read with \
             proc_pid_rusage). macpow does not print that counter. At every sample it takes \
             the CPU power the chip measured and divides it among the processes in \
             proportion to what the kernel counted for each (by CPU time where the kernel \
             counted nothing). So the processes together add up to the measured CPU power. \
             The split between the two kinds of cores follows the kernel's counter for the \
             fast ones (ri_penergy_nj).",
        ),
        doc(
            "Kernel & root daemons",
            "Processes of other users cannot be read without sudo. Their part of the CPU \
             power, by their share of the busy CPU time, and the memory power of what no \
             readable process holds go to this one row.",
        ),
        doc(
            "GPU",
            "The measured GPU power, divided by the GPU time each process used since the \
             last sample (accumulatedGPUTime of its Metal clients in the IORegistry). \
             WindowServer draws the desktop for everyone and gets its own share.",
        ),
        doc(
            "DRAM",
            "The measured memory power, divided by each process's share of the memory in \
             use (its physical footprint).",
        ),
        doc(
            "SSD",
            "The storage power, divided by the bytes each process read and wrote since the \
             last sample. A sample without disk activity charges nobody: the drive's idle \
             power belongs to no process.",
        ),
        doc(
            "Energy this session",
            "Everything charged to the process since macpow started, since the last reset \
             (r), or since the process started if that was later. A process that has \
             exited keeps its energy and stays listed for 30 seconds.",
        ),
        doc(
            "Memory",
            "Footprint is the physical footprint the kernel reports (ri_phys_footprint), \
             the number Activity Monitor shows as Memory. Peak is its highest value in the \
             life of the process. Change is its rate over the last 3 seconds.",
        ),
        doc(
            "Disk and network",
            "Disk: bytes the process itself read and wrote (ri_diskio_bytesread and \
             ri_diskio_byteswritten). Network: byte counters from nettop, refreshed every \
             2 seconds; the hosts are those of the sockets the process holds open, named \
             through DNS unless macpow runs with --no-dns.",
        ),
        doc(
            "Wakeups",
            "How often the process made a sleeping CPU core wake up (ri_interrupt_wkups, \
             Activity Monitor's Idle Wake Ups), and how often that woke the whole chip from \
             its deepest idle state (ri_pkg_idle_wkups, \"Package\"). A process that wakes \
             the chip often costs energy without using much CPU time.",
        ),
    ]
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

fn topic_docs(topic: &'static str) -> Vec<Doc> {
    match topic {
        "system" => vec![doc(
            "The whole Mac",
            "The power going into the system board, from the SMC sensor PSTR: a \
             measurement. Everything listed under it is a breakdown of this number, and \
             \"Rest of System\" is what the breakdown leaves over. On a Mac without that \
             sensor the row shows the sum of the chip's own counters instead.",
        )],
        "battery" => vec![doc(
            "Battery",
            "Voltage times current, as the battery's own gauge reports them. Power leaving \
             the battery is shown as a drain, power entering it as charge; the direction \
             comes from the current, not from whether a charger is plugged in. The gauge \
             publishes a new reading only every 15 to 60 seconds, so on battery the live \
             figure follows the system power (≈): with no charger the battery supplies all \
             of it. The session energy is always summed from the gauge's readings.",
        )],
        "adapter" => vec![doc(
            "Power adapter",
            "The power the charger delivers, from the SMC sensor PDTR. The lines under it \
             are the USB Power Delivery profiles the charger offers, and the one in use.",
        )],
        "soc" => vec![doc(
            "The chip (SoC)",
            "The sum of the chip's parts below. Each part comes from an energy counter \
             that the chip keeps and macOS publishes through IOReport: macpow reads the \
             counters twice and divides the difference by the time between. On macOS 27 \
             the usual counters (\"Energy Model\") stand still for ordinary programs; \
             macpow then reads the same energies from the AppleCLPC driver, and the rows \
             say where a value had to be estimated instead.",
        )],
        "cpu" => vec![doc(
            "CPU, clusters and cores",
            "The CPU total and the cluster totals are energy counters. Per-core power is \
             a counter too where macOS publishes it; where it does not (marked ≈), a \
             core's power is the cluster's power divided by how long each core ran at \
             each speed, weighted by voltage squared times frequency. The cores add up to \
             less than their cluster: the cluster also powers shared cache and logic. \
             The frequency shown is the average of the speeds the cores ran at, weighted \
             by time.",
        )],
        "gpu" => vec![doc(
            "GPU",
            "Power from the GPU's energy counter. The utilisation figures (device, \
             renderer, tiler) are the driver's own, read from the IORegistry; the \
             frequency is the time-weighted average of the GPU's performance states.",
        )],
        "rails" => vec![doc(
            "Other parts of the chip",
            "Neural engine (ANE), memory (DRAM), camera processor (ISP), media engine, \
             display engine, PCIe and the rest (\"fabric\") each have an energy counter of \
             their own. Where macOS gives no live counter for some of them, they are \
             shown as n/a, or together in one row: the chip's total minus everything that \
             is counted separately.",
        )],
        "vrm" => vec![doc(
            "Voltage regulators (VRM / PMIC)",
            "The chip runs at about one volt; regulators on the board make that from the \
             higher voltages they are fed, and lose some power as heat. The row is that \
             loss: the measured input of the regulators (SMC sensors PSVR, the 3.8 V \
             rail, PPMC, PPSC) minus what the chip's own counters say it used. The rows \
             under it divide the loss among the regulators in proportion to the energy \
             each took in: an estimate (≈). When not every part of the chip is counted \
             the loss cannot be told and is not shown.",
        )],
        "display" => vec![doc(
            "Display",
            format!(
                "The backlight. Measured where the SMC has a sensor for it (PBwo or PDBR). \
                 Otherwise a model (≈): the backlight's present current as a fraction of \
                 its maximum, times the panel's calibrated maximum current, times an \
                 assumed 6 V; or, without those, the brightness setting times \
                 {MAX_DISPLAY_W} W. Brightness in nits is the setting times the peak of \
                 the active display preset."
            ),
        )],
        "keyboard" => vec![doc(
            "Keyboard backlight",
            format!(
                "Measured where the SMC has the rail. Otherwise a model (≈): the backlight \
                 level, recovered from the duty cycle of its driver, times \
                 {MAX_KEYBOARD_W} W."
            ),
        )],
        "audio" => vec![doc(
            "Speakers",
            format!(
                "Measured where the SMC has the amplifier rails. Otherwise a model (≈): \
                 {AUDIO_IDLE_W} W while the output device is open, plus the volume \
                 squared times {MAX_SPEAKER_W} W while something plays. Whether something \
                 plays is taken from the power assertions audio apps hold."
            ),
        )],
        "ssd" => vec![doc(
            "Storage (SSD)",
            format!(
                "Measured on the flash memory's own supply rails where the SMC has them \
                 (two banks, listed separately). Otherwise a model (≈): {SSD_IDLE_W} W \
                 idle, rising with the bytes read and written per second to \
                 {SSD_MAX_ACTIVE_W} W at 3 GB/s. Read and Write are the block driver's \
                 byte counters, as rates."
            ),
        )],
        "network" => vec![doc(
            "Wi-Fi and Ethernet",
            "Wi-Fi power is measured where the SMC has the sensor (wiPm); otherwise a \
             model (≈) from signal strength, 0.1 W at a strong signal up to 0.8 W at a \
             weak one. Download and Upload are the interface's byte counters as rates. \
             Ethernet shows the link speed the interface reports; it has no power figure.",
        )],
        "bluetooth" => vec![doc(
            "Bluetooth",
            format!(
                "No sensor. A placeholder model (≈): {BT_PERIPHERAL_W} W for each \
                 connected device. The battery levels are the accessories' own reports, \
                 read every 10 seconds."
            ),
        )],
        "usb" => vec![doc(
            "USB",
            "A device row with ≤ shows the most current the device told the Mac it may \
             draw (its USB descriptor), as watts. What it draws at the moment is not \
             known, so this is a ceiling and is not subtracted from the system's power. \
             Where the SMC measures the ports' output, that total is a measurement.",
        )],
        "fans" => vec![doc(
            "Fans",
            format!(
                "Measured (voltage times current per fan) where the SMC has those \
                 sensors. Otherwise a model (≈): {MAX_FAN_W} W times the cube of the \
                 fan's speed as a fraction of its maximum. A Mac without fans has no \
                 such row."
            ),
        )],
        "rail_5v" => vec![doc(
            "5 V rail",
            "The SMC's reading of the 5 V supply that feeds fans, keyboard backlight and \
             port electronics. The part shown as other I/O is that reading minus fans \
             and keyboard.",
        )],
        "temperature" => vec![doc(
            "Temperatures",
            "SMC temperature sensors, read once a second. A value macpow could not read \
             in this cycle keeps its last reading for up to 10 seconds.",
        )],
        "rest" => vec![doc(
            "Rest of System",
            "The system's measured power minus everything listed above it. No sensor \
             stands behind this row: it collects what has no sensor of its own (the loss \
             of the main converter, parts that are always on) together with the error of \
             every estimate above. That is why it is marked ≈ and why it moves when an \
             estimate elsewhere is off.",
        )],
        "groups" => vec![doc(
            "A group of rows",
            "This row is a heading: its number is the sum of the rows under it, and it is \
             only as exact as they are.",
        )],
        _ => Vec::new(),
    }
}

/// What holds for every row.
fn general_docs() -> Vec<Doc> {
    vec![
        doc(
            "The two number columns",
            "The first is now: watts, or a rate, averaged over the window the a key \
             selects. The second is the session: energy in watt-hours (or bytes, or a \
             count) since macpow started or since the last reset (r). The percentage is \
             the row's share of the session total of its section.",
        ),
        doc(
            "Signs",
            "0.123 W: measured.  ≈0.123 W: estimated or a share.  ≤0.123 W: an upper \
             bound.  n/a: no source.  ❐: owns a window (w brings it forward).  [dead]: \
             exited less than 30 seconds ago.",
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

    fn explain_at(rows: &[TreeRow], cursor: usize, m: &Metrics) -> Explanation {
        explain(&ExplainInput {
            rows,
            cursor,
            metrics: m,
            inspector: &HashMap::new(),
        })
    }

    fn headings(e: &Explanation) -> Vec<&str> {
        e.docs.iter().map(|d| d.heading.as_str()).collect()
    }

    fn value_of<'a>(e: &'a Explanation, name: &str) -> Option<&'a str> {
        e.facts.iter().find_map(|f| match f {
            Fact::Pair(n, v) if n == name => Some(v.as_str()),
            _ => None,
        })
    }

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
        // Its own topic, then the chip's, then the whole Mac's; the general
        // ones last. The core and its cluster share one topic.
        assert_eq!(
            headings(&e),
            [
                "How this number is known",
                "CPU, clusters and cores",
                "The chip (SoC)",
                "The whole Mac",
                "The two number columns",
                "Signs",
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
        assert!(e.docs[0].body.starts_with("≈ marks an estimate"));
        assert_eq!(headings(&e)[1], "Rest of System");

        let rows = [row("system", None, "Mac"), rest().power_unavailable()];
        let e = explain_at(&rows, 1, &Metrics::default());
        assert_eq!(value_of(&e, "Kind"), Some("n/a: no source"));
        assert!(e.docs[0].body.contains("It is not zero"));

        let bound = TreeRow::pw_max("usb_dev", None, "", "Hub", 2.5, 0.0, Default::default());
        let e = explain_at(&[bound], 0, &Metrics::default());
        assert_eq!(value_of(&e, "Kind"), Some("≤ upper bound"));
        assert_eq!(headings(&e)[1], "USB");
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
            session_net_rx_bytes: 1 << 20,
            ..Default::default()
        }
    }

    fn software_rows() -> Vec<TreeRow> {
        let mut header = TreeRow::pw_est(
            "software",
            None,
            "",
            "Software",
            5.0,
            1.0,
            Default::default(),
        );
        header.root_pid = None;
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
            all_procs_power_w: 9.0,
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
        assert_eq!(value_of(&e, "  Super"), Some("≈1.500 W"));
        assert_eq!(value_of(&e, "CPU time"), Some("12.34 s"));
        assert!(e
            .facts
            .contains(&Fact::Heading("Power now  ≈3.000 W".into())));
        assert!(e
            .facts
            .contains(&Fact::Heading("Energy this session  ≈2.000 Wh".into())));
        // Every tab's numbers are there, whichever tab is open.
        for heading in ["Memory", "Disk", "Network", "Wakeups"] {
            assert!(
                e.facts.contains(&Fact::Heading(heading.into())),
                "{heading}"
            );
        }
        let docs = headings(&e);
        assert_eq!(docs[0], "How this number is known");
        assert_eq!(docs[1], "Power of a process");
        assert!(docs.contains(&"CPU") && docs.contains(&"Wakeups"));

        // A part of the process (its GPU row) is explained with the process.
        let part = explain_at(&rows, 3, &m);
        assert_eq!(part.title, "GPU (Metal)");
        assert_eq!(value_of(&part, "PID"), Some("101"));
    }

    #[test]
    fn a_group_row_shows_the_sums_of_its_processes() {
        let rows = software_rows();
        let m = metrics_with_processes();
        let e = explain_at(&rows, 1, &m);
        assert_eq!(value_of(&e, "Processes"), Some("2 (2 running)"));
        assert_eq!(value_of(&e, "Power now"), Some("≈6.000 W"));
        assert_eq!(value_of(&e, "PID"), None);
        assert_eq!(headings(&e)[1], "Power of a process");

        // The Software heading: all processes, and those that cannot be read.
        let all = explain_at(&rows, 0, &m);
        assert_eq!(value_of(&all, "Tracked"), Some("3"));
        assert_eq!(
            value_of(&all, "Not readable"),
            Some("7 (other users'; needs sudo)")
        );
    }

    #[test]
    fn the_live_derivation_of_a_row_is_shown_with_it() {
        let rows = [row("vrm", None, "VRM / PMIC")];
        let inspector = HashMap::from([("vrm", "12.0W in − SoC 10.5W = 1.5W loss".to_string())]);
        let e = explain(&ExplainInput {
            rows: &rows,
            cursor: 0,
            metrics: &Metrics::default(),
            inspector: &inspector,
        });
        assert!(e
            .facts
            .contains(&Fact::Text("12.0W in − SoC 10.5W = 1.5W loss".into())));
        assert_eq!(headings(&e)[1], "Voltage regulators (VRM / PMIC)");
    }

    #[test]
    fn every_topic_has_a_text_and_no_cursor_is_no_panic() {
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
            let docs = topic_docs(topic);
            assert!(!docs.is_empty(), "{key}: topic {topic} has no text");
            assert!(docs.iter().all(|d| d.body.len() > 60), "{key}");
        }
        assert_eq!(topic_of("gpu_sram"), Some("rails"));
        assert_eq!(topic_of("gpu_tiler"), Some("gpu"));
        assert_eq!(topic_of("display_ext"), Some("rails"));
        assert_eq!(topic_of("something_else"), None);

        let e = explain_at(&[], 3, &Metrics::default());
        assert_eq!(e.title, "nothing selected");
        assert_eq!(headings(&e), ["The two number columns", "Signs"]);
    }
}
