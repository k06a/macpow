use crate::metrics::assign_usb_port_power;
use crate::process_power::is_session_boundary;
use crate::sma::TimeSma;
use crate::types::*;
use crate::ui::format::{app_group_name, strip_control_chars, PowerPrefix, HISTORY_LEN};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Instant;

/// Primary telemetry projection of the `Software` section (`Tab` / `m` / `1`..`5` or click).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SoftwareMode {
    /// CPU + GPU + SSD power (`W` / `Wh` + thermal watt chart).
    #[default]
    Power,
    /// Physical RAM (`±ΔRAM/s` SMA rate + `Used RAM` footprint + Used RAM chart).
    Memory,
    /// Disk I/O (`read + write` rate in `B/s..MB/s`, session total, throughput chart).
    Disk,
    /// Network I/O (`rx + tx` rate in `B/s..MB/s`, session total, throughput chart).
    Network,
    /// Package idle wakeups (`wakeups/s` + session total) — explains deep-idle drain.
    Wakeups,
}

impl SoftwareMode {
    pub const ALL: [Self; 5] = [
        Self::Power,
        Self::Memory,
        Self::Disk,
        Self::Network,
        Self::Wakeups,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::Power => Self::Memory,
            Self::Memory => Self::Disk,
            Self::Disk => Self::Network,
            Self::Network => Self::Wakeups,
            Self::Wakeups => Self::Power,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Power => Self::Wakeups,
            Self::Memory => Self::Power,
            Self::Disk => Self::Memory,
            Self::Network => Self::Disk,
            Self::Wakeups => Self::Network,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Power => "power",
            Self::Memory => "mem",
            Self::Disk => "disk",
            Self::Network => "net",
            Self::Wakeups => "wake",
        }
    }

    pub fn tab_label(self) -> &'static str {
        match self {
            Self::Power => "Power¹",
            Self::Memory => "Memory²",
            Self::Disk => "Disk³",
            Self::Network => "Net⁴",
            Self::Wakeups => "Wakeups⁵",
        }
    }

    pub fn compact_tab_label(self) -> &'static str {
        match self {
            Self::Power => "Pwr¹",
            Self::Memory => "Mem²",
            Self::Disk => "Disk³",
            Self::Network => "Net⁴",
            Self::Wakeups => "Wake⁵",
        }
    }

    pub fn column_headers(self) -> (&'static str, &'static str) {
        match self {
            Self::Power => ("Power", "Energy"),
            Self::Memory => ("ΔRAM/s", "Used RAM"),
            Self::Disk => ("Disk/s", "Disk Tot"),
            Self::Network => ("Net/s", "Net Tot"),
            Self::Wakeups => ("Wake/s", "Wake Tot"),
        }
    }
}

/// Active sort criterion within the current [`SoftwareMode`] (`s` key).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessSlice {
    /// Instantaneous rate right now (`W`, `|ΔRAM/s|`, `B/s`, or `wakeups/s`).
    Power,
    /// Session total (`Wh`, `Used RAM`, bytes, or wakeups).
    #[default]
    Cumulative,
    /// Case-insensitive alphabetical order (`A–Z`) — freezes rows in place without jitter.
    Name,
}

impl ProcessSlice {
    pub fn next(self) -> Self {
        match self {
            Self::Cumulative => Self::Power,
            Self::Power => Self::Name,
            Self::Name => Self::Cumulative,
        }
    }

    pub fn label_for(self, mode: SoftwareMode) -> &'static str {
        match (self, mode) {
            (Self::Power, SoftwareMode::Power) => "power",
            (Self::Power, SoftwareMode::Memory) => "delta",
            (Self::Power, _) => "rate",
            (Self::Cumulative, SoftwareMode::Memory) => "used",
            (Self::Cumulative, _) => "total",
            (Self::Name, _) => "name",
        }
    }
}

/// Power of the SoC rows shown inside the `SoC` subtree (excludes `display_soc`,
/// `display_ext`, and `pcie`, which are displayed under `Display` and
/// `Peripherals` in the tree so no watt is counted twice).
pub fn soc_core_watts(soc: &SocPower) -> f32 {
    (soc.total_w - soc.display_soc_w - soc.display_ext_w - soc.pcie_w).max(0.0)
}

/// Total USB power and whether it is measured: the `PUSB` rail, else what the
/// USB-C port controllers report they source, else the sum of what the
/// attached devices declare they may draw (`bMaxPower`), which is an upper
/// bound and not a reading.
pub fn total_usb_watts(m: &Metrics) -> (f32, bool) {
    if m.usb_rail_measured() {
        (m.usb_power_smc_w, true)
    } else if m.usb_power_out_w > 0.0 || !m.usb_power_per_port.is_empty() {
        // A port that sources power is listed even while it reads 0 W.
        (m.usb_power_out_w, true)
    } else {
        let descriptor_sum: f32 = m
            .usb_devices
            .iter()
            .map(|d| d.power_ma.unwrap_or(0) as f32 * 5.0 / 1000.0)
            .sum();
        (descriptor_sum, false)
    }
}

/// The USB power that counts against the system total: the measured value.
/// A declared maximum is what a device may draw, not what it draws; taking it
/// out of the measured system power would hide that much real consumption
/// from "Rest of System".
pub fn accounted_usb_watts(m: &Metrics) -> f32 {
    match total_usb_watts(m) {
        (watts, true) => watts,
        (_, false) => 0.0,
    }
}

macro_rules! sma_fields {
    ($($f:ident),*) => {
        pub struct MetricsSma { $( pub $f: TimeSma, )* }
        impl MetricsSma {
            pub fn new(w: f64) -> Self { Self { $( $f: TimeSma::new(w), )* } }
            pub fn set_all_windows(&mut self, s: f64) { $( self.$f.set_window(s); )* }
        }
    }
}

sma_fields!(
    soc_core,
    vrm_loss,
    vrm_input,
    vrm_psvr,
    vrm_3v8,
    vrm_ppmc,
    vrm_ppsc,
    cpu,
    ecpu,
    pcpu,
    gpu,
    ane,
    dram,
    gpu_sram,
    isp,
    display_soc,
    display_ext,
    pcie,
    media,
    fabric,
    ssd,
    ssd_b0,
    ssd_b1,
    display,
    backlight,
    keyboard,
    audio,
    fan_total,
    rail_5v,
    wifi,
    bluetooth,
    usb,
    sys,
    battery,
    adapter,
    net_down,
    net_up,
    eth_down,
    eth_up,
    wifi_down,
    wifi_up,
    ecpu_freq,
    pcpu_freq,
    gpu_freq
);

impl MetricsSma {
    pub fn push_metrics(&mut self, m: &Metrics) {
        self.soc_core.push(soc_core_watts(&m.soc));
        self.vrm_loss.push(m.vrm_loss_w());
        self.vrm_input.push(m.smc_rails.vrm_input_w);
        self.vrm_psvr.push(m.smc_rails.soc_vrm_w);
        self.vrm_3v8.push(m.smc_rails.mvr_3v8_w);
        self.vrm_ppmc.push(m.smc_rails.pmic_master_w);
        self.vrm_ppsc.push(m.smc_rails.pmic_slave_w);
        self.cpu.push(m.soc.cpu_w);
        self.ecpu.push(m.soc.ecpu_total_w());
        self.pcpu.push(m.soc.pcpu_total_w());
        self.gpu.push(m.soc.gpu_w);
        self.ane.push(m.soc.ane_w);
        self.dram.push(m.soc.dram_w);
        self.gpu_sram.push(m.soc.gpu_sram_w);
        self.isp.push(m.soc.isp_w);
        self.display_soc.push(m.soc.display_soc_w);
        self.display_ext.push(m.soc.display_ext_w);
        self.pcie.push(m.soc.pcie_w);
        self.media.push(m.soc.media_w);
        self.fabric.push(m.soc.fabric_w);
        let (ssd_eff, _) = m.effective_ssd_w();
        self.ssd.push(ssd_eff);
        self.ssd_b0.push(m.smc_rails.ssd_bank0_w);
        self.ssd_b1.push(m.smc_rails.ssd_bank1_w);
        self.display.push(m.display.estimated_power_w);
        self.backlight.push(if m.backlight_measured() {
            m.backlight_power_w
        } else {
            m.display.estimated_power_w
        });
        let (kbd_eff, _) = m.effective_keyboard_w();
        self.keyboard.push(kbd_eff);
        let (aud_eff, _) = m.effective_audio_w();
        self.audio.push(aud_eff);
        let (fans_eff, _) = m.effective_fans_w();
        self.fan_total.push(fans_eff);
        self.rail_5v.push(m.rail_5v_io_w());
        self.wifi.push(if m.wifi_measured() {
            m.wifi_power_w
        } else {
            m.wifi.estimated_power_w
        });
        self.bluetooth.push(m.bluetooth_power_w);
        let (usb_w, _) = total_usb_watts(m);
        self.usb.push(usb_w);
        self.sys.push(m.sys_power_w);
        self.battery.push(m.battery_flow_w().0);

        let disp_w = self.backlight.get() + self.display_soc.get() + self.display_ext.get();
        let periph_w = self.wifi.get() + self.bluetooth.get() + self.pcie.get() + self.usb.get();
        let subsystems_w = self.soc_core.get()
            + self.vrm_loss.get()
            + self.ssd.get()
            + disp_w
            + self.keyboard.get()
            + self.audio.get()
            + self.fan_total.get()
            + self.rail_5v.get()
            + periph_w;
        let sys_draw = self.sys.get().max(subsystems_w);
        let batt_from_adapter = (-m.battery.drain_w) as f32;
        let adapter_draw = if m.adapter.connected {
            (sys_draw + batt_from_adapter).max(0.0)
        } else {
            0.0
        };
        self.adapter.push(adapter_draw);

        self.net_down.push(m.network.bytes_in_per_sec as f32);
        self.net_up.push(m.network.bytes_out_per_sec as f32);
        self.eth_down.push(m.eth_network.bytes_in_per_sec as f32);
        self.eth_up.push(m.eth_network.bytes_out_per_sec as f32);
        self.wifi_down.push(m.wifi_network.bytes_in_per_sec as f32);
        self.wifi_up.push(m.wifi_network.bytes_out_per_sec as f32);
        self.ecpu_freq.push(m.soc.ecpu_freq_mhz as f32);
        self.pcpu_freq.push(m.soc.pcpu_freq_mhz as f32);
        self.gpu_freq.push(m.soc.gpu_freq_mhz as f32);
    }
}

/// Computes an upper bound on how many chart samples could ever be visible at once
/// on the widest connected display (even if the user maximizes the terminal window
/// at a compact font size), clamped to `HISTORY_LEN..=512`.
pub fn max_screen_chart_cols() -> usize {
    let widest_px = crate::metrics::widest_active_display_px();
    if widest_px == 0 {
        return HISTORY_LEN;
    }
    // Even with a compact 6pt–7pt monospace font (~6 logical px per cell) minus
    // 9 columns of Y-axis + box borders, a maximized window cannot show more columns.
    (widest_px / 6).saturating_sub(9).clamp(HISTORY_LEN, 512)
}

/// Compact, self-pruning history series bounded by `max_history_len`.
///
/// - Constant series (such as unchanging `Used RAM` on hundreds of sleeping processes)
///   live inline as `Uniform { val, len }` with **0 heap bytes**.
/// - Changing series use `f32` (`4 B`/sample instead of `8 B`), collapse back to
///   `Uniform` once steady, and report `is_all_zero()` once the entire visible window
///   has decayed to `0.0` so idle per-process series are evicted from `history`.
#[derive(Clone, Debug)]
pub enum HistoryBuf {
    Uniform {
        val: f32,
        len: u16,
    },
    Ring {
        buf: VecDeque<f32>,
        zero_run: u16,
        same_run: u16,
    },
}

impl HistoryBuf {
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Uniform { len, .. } => *len as usize,
            Self::Ring { buf, .. } => buf.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn back(&self) -> Option<f64> {
        match self {
            Self::Uniform { val, len } => (*len > 0).then_some(*val as f64),
            Self::Ring { buf, .. } => buf.back().map(|&v| v as f64),
        }
    }

    #[inline]
    pub fn tail_stats(&self, max_points: usize) -> (usize, usize, f64) {
        if max_points == 0 {
            return (self.len(), 0, 0.0);
        }
        match self {
            Self::Uniform { val, len } => {
                let total = *len as usize;
                let skip = total.saturating_sub(max_points);
                let vis_len = total - skip;
                let mx = if vis_len > 0 {
                    (*val as f64).max(0.0)
                } else {
                    0.0
                };
                (skip, vis_len, mx)
            }
            Self::Ring { buf, .. } => {
                let skip = buf.len().saturating_sub(max_points);
                let vis_len = buf.len() - skip;
                let mx = buf.iter().skip(skip).fold(0.0f32, |a, &b| a.max(b)) as f64;
                (skip, vis_len, mx)
            }
        }
    }

    #[inline]
    pub fn tail_value(&self, skip: usize, ci: usize) -> f64 {
        match self {
            Self::Uniform { val, .. } => *val as f64,
            Self::Ring { buf, .. } => buf.get(skip + ci).copied().unwrap_or(0.0) as f64,
        }
    }

    pub fn trim_to(&mut self, cap: usize) {
        let cap16 = cap.min(u16::MAX as usize) as u16;
        match self {
            Self::Uniform { len, .. } => {
                *len = (*len).min(cap16);
            }
            Self::Ring {
                buf,
                zero_run,
                same_run,
            } => {
                while buf.len() > cap {
                    buf.pop_front();
                }
                let blen = buf.len().min(u16::MAX as usize) as u16;
                *zero_run = (*zero_run).min(blen);
                *same_run = (*same_run).min(blen);
            }
        }
    }

    /// Appends `v`, trimming anything older than `cap`. Returns `true` when every
    /// retained sample in the buffer is `0.0` (eligible for sparse eviction).
    pub fn push(&mut self, v: f32, cap: usize) -> bool {
        let cap = cap.max(1).min(u16::MAX as usize);
        let cap16 = cap as u16;
        match self {
            Self::Uniform { val, len } => {
                if v.to_bits() == val.to_bits() {
                    *len = len.saturating_add(1).min(cap16);
                    return v == 0.0;
                }
                let prev_len = (*len as usize).min(cap.saturating_sub(1));
                let init_cap = (prev_len + 16).min(cap + 1);
                let mut dq = VecDeque::with_capacity(init_cap);
                dq.resize(prev_len, *val);
                dq.push_back(v);
                let zrun = if v == 0.0 { 1 } else { 0 };
                *self = Self::Ring {
                    buf: dq,
                    zero_run: zrun,
                    same_run: 1,
                };
                false
            }
            Self::Ring {
                buf,
                zero_run,
                same_run,
            } => {
                let same_as_prev = buf.back().is_some_and(|prev| prev.to_bits() == v.to_bits());
                buf.push_back(v);
                while buf.len() > cap {
                    buf.pop_front();
                }
                let blen = buf.len() as u16;
                if v == 0.0 {
                    *zero_run = zero_run.saturating_add(1).min(blen);
                } else {
                    *zero_run = 0;
                }
                if same_as_prev {
                    *same_run = same_run.saturating_add(1).min(blen);
                } else {
                    *same_run = 1;
                }
                if *zero_run >= blen {
                    return true;
                }
                if *same_run >= blen && blen >= 16 {
                    *self = Self::Uniform { val: v, len: blen };
                }
                false
            }
        }
    }
}

struct ProcKeySlot {
    main_key: &'static str,
    io_keys: [Option<&'static str>; 18],
}

pub struct SessionState {
    pub started_at: Instant,
    pub baseline: CumulativeTotals,
    pub adapter_est_wh: f64,
    prev_adapter_smc_wh: Option<f64>,
    pub adapter_pdo_wh: BTreeMap<(u32, u32), f64>,
    adapter_pdo_keys: HashMap<(u32, u32), &'static str>,
    last_ingest_at: Option<Instant>,
    screen_max_cap: usize,
    max_history_len: usize,
    pub history: HashMap<&'static str, HistoryBuf>,
    pub current_by_key: HashMap<&'static str, f64>,
    pub prefix_by_key: HashMap<&'static str, PowerPrefix>,
    pub labels: HashMap<&'static str, String>,
    /// Multi-dimensional Inspector summary line for the bottom border of charts.
    pub inspector_by_key: HashMap<&'static str, String>,
    hw_core_keys: HashMap<i32, &'static str>,
    proc_slot_by_pid: HashMap<i32, u32>,
    proc_slots: Vec<ProcKeySlot>,
    free_proc_slots: Vec<u32>,
    group_slot_by_root: HashMap<i32, u32>,
    group_slots: Vec<[&'static str; 6]>,
    free_group_slots: Vec<u32>,
    sub_slot_by_id: HashMap<(i32, u32), (u32, u64)>,
    sub_slots: Vec<[&'static str; 6]>,
    free_sub_slots: Vec<u32>,
    endpoint_slot_by_id: HashMap<(u8, i32, u32, String), (u32, u64)>,
    endpoint_keys_by_owner: HashMap<(u8, i32), Vec<(u32, String)>>,
    endpoint_slots: Vec<[&'static str; 6]>,
    free_endpoint_slots: Vec<u32>,
    pub collapsed_seeded: HashSet<&'static str>,
    sub_last_seq: HashMap<&'static str, u64>,
    tick_seq: u64,
    gen_seq: u64,
    usb_loc_keys: HashMap<(u32, u8), &'static str>,
    proc_starts: HashMap<i32, u64>,
    pub proc_baseline: HashMap<i32, f64>,
    pub proc_base_res: HashMap<i32, [f64; 5]>,
    pub proc_total_baseline: f64,
    pub proc_disk_total_baseline: u64,
    pub proc_net_total_baseline: u64,
    pub proc_wakeups_total_baseline: u64,
    pub proc_base_disk: HashMap<i32, (u64, u64)>,
    pub proc_base_net: HashMap<i32, (u64, u64)>,
    pub proc_base_endpoints: HashMap<(i32, String), (u64, u64)>,
    pub proc_base_wakeups: HashMap<i32, u64>,
    /// Per process: package wake-ups and page-ins at the last reset. The rows
    /// that show them sit under rows that are counted from the reset, and
    /// must not show more than their parent.
    pub proc_base_pkg_wakeups: HashMap<i32, u64>,
    pub proc_base_pageins: HashMap<i32, u64>,
    /// Per USB device (by location id): bytes read and written at the last
    /// reset.
    pub usb_base_bytes: HashMap<u32, (u64, u64)>,
    /// The parent row of every row and chart key built so far. Lets the tree
    /// find the folded ancestors of a pinned chart, to build its row anyway.
    parent_of: HashMap<&'static str, &'static str>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionState {
    pub fn new() -> Self {
        let screen_cap = max_screen_chart_cols();
        Self {
            started_at: Instant::now(),
            baseline: CumulativeTotals::default(),
            adapter_est_wh: 0.0,
            prev_adapter_smc_wh: None,
            adapter_pdo_wh: BTreeMap::new(),
            adapter_pdo_keys: HashMap::new(),
            last_ingest_at: None,
            screen_max_cap: screen_cap,
            max_history_len: screen_cap,
            history: HashMap::with_capacity(256),
            current_by_key: HashMap::with_capacity(256),
            prefix_by_key: HashMap::with_capacity(256),
            labels: HashMap::with_capacity(256),
            inspector_by_key: HashMap::with_capacity(256),
            hw_core_keys: HashMap::new(),
            proc_slot_by_pid: HashMap::new(),
            proc_slots: Vec::new(),
            free_proc_slots: Vec::new(),
            group_slot_by_root: HashMap::new(),
            group_slots: Vec::new(),
            free_group_slots: Vec::new(),
            sub_slot_by_id: HashMap::new(),
            sub_slots: Vec::new(),
            free_sub_slots: Vec::new(),
            endpoint_slot_by_id: HashMap::new(),
            endpoint_keys_by_owner: HashMap::new(),
            endpoint_slots: Vec::new(),
            free_endpoint_slots: Vec::new(),
            collapsed_seeded: HashSet::new(),
            sub_last_seq: HashMap::new(),
            tick_seq: 0,
            gen_seq: 0,
            usb_loc_keys: HashMap::new(),
            proc_starts: HashMap::new(),
            proc_baseline: HashMap::new(),
            proc_base_res: HashMap::new(),
            proc_total_baseline: 0.0,
            proc_disk_total_baseline: 0,
            proc_net_total_baseline: 0,
            proc_wakeups_total_baseline: 0,
            proc_base_disk: HashMap::new(),
            proc_base_net: HashMap::new(),
            proc_base_endpoints: HashMap::new(),
            proc_base_wakeups: HashMap::new(),
            proc_base_pkg_wakeups: HashMap::new(),
            proc_base_pageins: HashMap::new(),
            usb_base_bytes: HashMap::new(),
            parent_of: HashMap::new(),
        }
    }

    /// Records that the row or chart `key` sits under the row `parent`.
    pub fn note_parent(&mut self, key: &'static str, parent: &'static str) {
        if key != parent {
            self.parent_of.insert(key, parent);
        }
    }

    /// The rows above `key` that are in `folded`, nearest first: what hides
    /// the row of `key` from the tree. Empty if the row is in view, or if
    /// `key` has never been built.
    pub fn folded_ancestors(
        &self,
        key: &'static str,
        folded: &HashSet<&'static str>,
    ) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut cur = key;
        // Trees are a handful of levels deep; the bound only guards against
        // a cycle left behind by recycled keys.
        for _ in 0..16 {
            let Some(&parent) = self.parent_of.get(cur) else {
                break;
            };
            if folded.contains(parent) && !out.contains(&parent) {
                out.push(parent);
            }
            cur = parent;
        }
        out
    }

    #[cfg(test)]
    pub fn max_history_len(&self) -> usize {
        self.max_history_len
    }

    pub fn gen_seq(&self) -> u64 {
        self.gen_seq
    }

    pub fn has_chart_series(&self, key: &'static str) -> bool {
        self.history.contains_key(key) || self.current_by_key.contains_key(key)
    }

    /// Adapts `max_history_len` to terminal resizes (always keeping enough samples for a
    /// full-screen window on the widest monitor while immediately trimming any samples
    /// older than the maximum visible chart width).
    pub fn adapt_history_cap(&mut self, term_cols: usize) {
        let plot_cols = term_cols.saturating_sub(9);
        let needed = plot_cols.max(self.screen_max_cap).clamp(HISTORY_LEN, 1024);
        if needed != self.max_history_len {
            let shrank = needed < self.max_history_len;
            self.max_history_len = needed;
            if shrank {
                for buf in self.history.values_mut() {
                    buf.trim_to(needed);
                }
            }
        }
    }

    pub fn push_history(&mut self, key: &'static str, val: f64) {
        let cap = self.max_history_len;
        let v32 = val as f32;
        if let Some(buf) = self.history.get_mut(key) {
            let _ = buf.push(v32, cap);
        } else {
            self.history
                .insert(key, HistoryBuf::Uniform { val: v32, len: 1 });
        }
    }

    /// Sparse history append for per-process / group / endpoint series:
    /// - Never allocates when `val == 0.0` and no series exists yet.
    /// - Stores constant non-zero series inline in `HistoryBuf::Uniform` (0 heap bytes).
    /// - Evicts the series from `self.history` once all `max_history_len` samples decay
    ///   back to `0.0` (unless `is_pinned`), preventing unbounded idle buffer retention.
    #[inline]
    pub fn push_history_sparse(&mut self, key: &'static str, val: f64) {
        self.push_history_sparse_inner(key, val, false);
    }

    #[inline]
    fn push_history_sparse_inner(&mut self, key: &'static str, val: f64, is_pinned: bool) {
        let cap = self.max_history_len;
        let v32 = val as f32;
        if v32 != 0.0 {
            if let Some(buf) = self.history.get_mut(key) {
                let _ = buf.push(v32, cap);
            } else {
                let prior_ticks = (self.tick_seq as usize)
                    .saturating_sub(1)
                    .min(cap.saturating_sub(1));
                let new_buf = if prior_ticks == 0 {
                    HistoryBuf::Uniform { val: v32, len: 1 }
                } else {
                    let init_cap = (prior_ticks + 16).min(cap + 1);
                    let mut dq = VecDeque::with_capacity(init_cap);
                    dq.resize(prior_ticks, 0.0);
                    dq.push_back(v32);
                    HistoryBuf::Ring {
                        buf: dq,
                        zero_run: 0,
                        same_run: 1,
                    }
                };
                self.history.insert(key, new_buf);
            }
        } else if let Some(buf) = self.history.get_mut(key) {
            let all_zero = buf.push(0.0, cap);
            if all_zero && !is_pinned {
                self.history.remove(key);
            }
        }
    }

    #[inline]
    fn push_proc_io_sparse(&mut self, pid: i32, kind: u8, val: f64, pinned: &[&'static str]) {
        if (val as f32) == 0.0 {
            let existing = self
                .proc_slot_by_pid
                .get(&pid)
                .and_then(|&s| self.proc_slots[s as usize].io_keys[(kind as usize).min(17)]);
            if let Some(k) = existing {
                self.push_history_sparse_inner(k, 0.0, pinned.contains(&k));
            }
        } else {
            let k = self.proc_sub_key(pid, kind);
            self.push_history_sparse_inner(k, val, pinned.contains(&k));
        }
    }

    /// Starts the session over: totals and the timer count from `m`, the
    /// latest sample, and the charts start empty.
    ///
    /// The smoothed power readings are left as they are. They are not
    /// totals of the session, and clearing them would show every hardware
    /// row at 0 W until the next sample arrives (up to a minute at
    /// `--interval 60000`).
    pub fn reset(&mut self, m: &Metrics) {
        self.started_at = Instant::now();
        self.baseline = m.cumulative.clone();
        self.tick_seq = 0;
        self.gen_seq = self.gen_seq.wrapping_add(1);
        self.adapter_est_wh = 0.0;
        self.prev_adapter_smc_wh = Some(m.cumulative.adapter_smc_wh);
        self.adapter_pdo_wh.clear();
        self.history.clear();
        self.sub_last_seq.clear();
        self.current_by_key.clear();
        self.prefix_by_key.clear();
        self.inspector_by_key.clear();

        let procs = active_process_slice_source(m);
        let synthetic = m.process_candidates.is_empty();
        self.proc_baseline = procs.iter().map(|p| (p.pid, p.energy_mj)).collect();
        self.proc_base_res = procs
            .iter()
            .map(|p| {
                (
                    p.pid,
                    [
                        p.pcpu_energy_mj,
                        p.ecpu_energy_mj,
                        p.gpu_energy_mj,
                        p.dram_energy_mj,
                        p.ssd_energy_mj,
                    ],
                )
            })
            .collect();
        self.proc_base_disk = procs
            .iter()
            .map(|p| {
                let dr = if synthetic && p.session_disk_read_bytes == 0 {
                    p.disk_read_bytes
                } else {
                    p.session_disk_read_bytes
                };
                let dw = if synthetic && p.session_disk_write_bytes == 0 {
                    p.disk_write_bytes
                } else {
                    p.session_disk_write_bytes
                };
                (p.pid, (dr, dw))
            })
            .collect();
        self.proc_base_net = procs
            .iter()
            .map(|p| {
                let rx = if synthetic && p.session_net_rx_bytes == 0 {
                    p.net_rx_bytes
                } else {
                    p.session_net_rx_bytes
                };
                let tx = if synthetic && p.session_net_tx_bytes == 0 {
                    p.net_tx_bytes
                } else {
                    p.session_net_tx_bytes
                };
                (p.pid, (rx, tx))
            })
            .collect();
        self.proc_base_endpoints = procs
            .iter()
            .flat_map(|p| {
                p.net_endpoints.iter().map(move |ep| {
                    (
                        (p.pid, ep.host.clone()),
                        (ep.session_rx_bytes, ep.session_tx_bytes),
                    )
                })
            })
            .collect();
        self.proc_base_wakeups = procs.iter().map(|p| (p.pid, p.session_wakeups)).collect();
        self.proc_base_pkg_wakeups = procs
            .iter()
            .map(|p| (p.pid, p.session_pkg_wakeups))
            .collect();
        self.proc_base_pageins = procs.iter().map(|p| (p.pid, p.session_pageins)).collect();
        self.usb_base_bytes = m
            .usb_devices
            .iter()
            .filter(|d| d.location_id != 0)
            .map(|d| (d.location_id, (d.bytes_read, d.bytes_written)))
            .collect();
        self.proc_total_baseline = m.all_procs_energy_mj;
        self.proc_disk_total_baseline = m.all_procs_disk_bytes;
        self.proc_net_total_baseline = m.all_procs_net_bytes;
        self.proc_wakeups_total_baseline = m.all_procs_wakeups;
    }

    pub fn ingest(
        &mut self,
        m: &Metrics,
        sma: &mut MetricsSma,
        pinned: &[&'static str],
        collapsed: &mut HashSet<&'static str>,
    ) {
        sma.push_metrics(m);
        self.tick_seq = self.tick_seq.wrapping_add(1);
        self.gen_seq = self.gen_seq.wrapping_add(1);

        let now = Instant::now();
        let active_pdo = m.adapter.active_pdo();
        if let Some(prev) = self.last_ingest_at {
            let dt_h = now.duration_since(prev).as_secs_f64() / 3600.0;
            if m.adapter.connected {
                let delta_wh = if m.adapter_measured() {
                    self.prev_adapter_smc_wh
                        .map(|prev_smc| (m.cumulative.adapter_smc_wh - prev_smc).max(0.0))
                        .unwrap_or(0.0)
                } else {
                    let est = sma.adapter.get() as f64 * dt_h;
                    self.adapter_est_wh += est;
                    est
                };
                if let Some(pdo_key) = active_pdo {
                    *self.adapter_pdo_wh.entry(pdo_key).or_insert(0.0) += delta_wh;
                }
            }
        }
        self.prev_adapter_smc_wh = Some(m.cumulative.adapter_smc_wh);
        self.last_ingest_at = Some(now);

        let cur_adapter_w = if m.adapter.connected {
            if m.adapter_measured() {
                m.adapter_power_w as f64
            } else {
                sma.adapter.get() as f64
            }
        } else {
            0.0
        };
        let mut seen_pdos: Vec<(u32, u32)> = m
            .adapter
            .pdos
            .iter()
            .map(|p| (p.voltage_mv, p.current_ma))
            .collect();
        if let Some(act) = active_pdo {
            if !seen_pdos.contains(&act) {
                seen_pdos.push(act);
            }
        }
        for &hist_pdo in self.adapter_pdo_wh.keys() {
            if !seen_pdos.contains(&hist_pdo) {
                seen_pdos.push(hist_pdo);
            }
        }
        for &(mv, ma) in &seen_pdos {
            let pkey = self.adapter_pdo_key(mv, ma);
            let w_val = if Some((mv, ma)) == active_pdo {
                cur_adapter_w
            } else {
                0.0
            };
            self.push_history(pkey, w_val);
        }

        let soc_core_w = sma.soc_core.get();
        self.push_history("soc", soc_core_w as f64);
        self.push_history("cpu", m.soc.cpu_w as f64);
        self.push_history("ecpu", m.soc.ecpu_total_w() as f64);
        for (ci, core) in m
            .soc
            .ecpu_clusters
            .iter()
            .flat_map(|cl| cl.cores.iter())
            .enumerate()
        {
            let key = self.proc_key_for(-(ci as i32 + 1000));
            self.push_history(key, core.watts as f64);
        }
        self.push_history("pcpu", m.soc.pcpu_total_w() as f64);
        for (ci, core) in m.soc.pcpu_cluster.cores.iter().enumerate() {
            let key = self.proc_key_for(-(ci as i32 + 2000));
            self.push_history(key, core.watts as f64);
        }
        self.push_history("gpu", m.soc.gpu_w as f64);
        self.push_history("ane", m.soc.ane_w as f64);
        for (ai, (_, watts)) in m.soc.ane_parts.iter().enumerate() {
            let key = self.proc_key_for(-(ai as i32 + 3000));
            self.push_history(key, *watts as f64);
        }
        self.push_history("dram", m.soc.dram_w as f64);
        self.push_history("gpu_sram", m.soc.gpu_sram_w as f64);
        self.push_history("isp", m.soc.isp_w as f64);
        self.push_history("display_soc", m.soc.display_soc_w as f64);
        self.push_history("display_ext", m.soc.display_ext_w as f64);
        self.push_history("pcie", m.soc.pcie_w as f64);
        self.push_history("media", m.soc.media_w as f64);
        self.push_history("fabric", m.soc.fabric_w as f64);

        let vrm_loss_raw = m.vrm_loss_w();
        let vrm_share = if m.smc_rails.vrm_input_w > 0.0 {
            vrm_loss_raw / m.smc_rails.vrm_input_w
        } else {
            0.0
        };
        self.push_history("vrm", vrm_loss_raw as f64);
        self.push_history("vrm_psvr", (m.smc_rails.soc_vrm_w * vrm_share) as f64);
        self.push_history("vrm_3v8", (m.smc_rails.mvr_3v8_w * vrm_share) as f64);
        self.push_history("vrm_ppmc", (m.smc_rails.pmic_master_w * vrm_share) as f64);
        self.push_history("vrm_ppsc", (m.smc_rails.pmic_slave_w * vrm_share) as f64);

        let (ssd_raw, _) = m.effective_ssd_w();
        self.push_history("ssd", ssd_raw as f64);
        self.push_history("ssd_b0", m.smc_rails.ssd_bank0_w as f64);
        self.push_history("ssd_b1", m.smc_rails.ssd_bank1_w as f64);

        let bl_raw = if m.backlight_measured() {
            m.backlight_power_w
        } else {
            m.display.estimated_power_w
        };
        let disp_raw = bl_raw + m.soc.display_soc_w + m.soc.display_ext_w;
        self.push_history("display", disp_raw as f64);
        self.push_history("backlight", bl_raw as f64);
        let (kbd_raw, _) = m.effective_keyboard_w();
        self.push_history("keyboard", kbd_raw as f64);
        let (aud_raw, _) = m.effective_audio_w();
        self.push_history("audio", aud_raw as f64);
        let (fans_raw, _) = m.effective_fans_w();
        self.push_history("fans", fans_raw as f64);
        for (i, fan) in m.fans.iter().enumerate() {
            let fw = fan.smc_power_w.unwrap_or(fan.estimated_power_w);
            self.push_history(fan_key(i), fw as f64);
        }
        let rail_5v_raw = m.rail_5v_io_w();
        self.push_history("rail_5v", rail_5v_raw as f64);

        let (usb_total_w, _) = total_usb_watts(m);
        self.push_history("usb", usb_total_w as f64);
        {
            let (pp, orphan_ports) = assign_usb_port_power(&m.usb_power_per_port, &m.usb_devices);
            for (i, d) in m.usb_devices.iter().enumerate() {
                let watts = pp[i].unwrap_or(d.power_ma.unwrap_or(0) as f32 * 5.0 / 1000.0);
                let key = usb_device_key(&mut self.usb_loc_keys, d.location_id, i, 0);
                self.push_history(key, watts as f64);
                if d.location_id != 0 {
                    let (rr, rw) = m
                        .cumulative
                        .usb_device_rates
                        .get(&d.location_id)
                        .copied()
                        .unwrap_or((0.0, 0.0));
                    let rkey = usb_device_key(&mut self.usb_loc_keys, d.location_id, i, 1);
                    let wkey = usb_device_key(&mut self.usb_loc_keys, d.location_id, i, 2);
                    self.push_history(rkey, rr);
                    self.push_history(wkey, rw);
                }
            }
            for &pi in &orphan_ports {
                let port = &m.usb_power_per_port[pi];
                self.push_history(usb_port_key(port.port_index), port.power_w as f64);
            }
        }

        let wifi_raw = if m.wifi_measured() {
            m.wifi_power_w
        } else {
            m.wifi.estimated_power_w
        };
        self.push_history("wifi", wifi_raw as f64);
        self.push_history("bluetooth", m.bluetooth_power_w as f64);
        self.push_history("eth_down", m.eth_network.bytes_in_per_sec);
        self.push_history("eth_up", m.eth_network.bytes_out_per_sec);
        self.push_history("wifi_down", m.wifi_network.bytes_in_per_sec);
        self.push_history("wifi_up", m.wifi_network.bytes_out_per_sec);
        self.push_history("disk_read", m.disk.read_bytes_per_sec);
        self.push_history("disk_write", m.disk.write_bytes_per_sec);

        // As in the tree: only measured USB power is part of this total and
        // of what is taken out of the system power below.
        let periph_raw =
            wifi_raw + m.bluetooth_power_w + m.soc.pcie_w + accounted_usb_watts(m) + rail_5v_raw;
        self.push_history("peripherals", periph_raw as f64);
        let human_io_raw = kbd_raw + aud_raw + fans_raw;
        self.push_history("human_io", human_io_raw as f64);

        let subsystems_raw =
            soc_core_watts(&m.soc) + vrm_loss_raw + ssd_raw + disp_raw + human_io_raw + periph_raw;
        let rest_raw = (m.sys_power_w - subsystems_raw).max(0.0);
        self.push_history("rest_of_sys", rest_raw as f64);

        self.push_history("system", m.sys_power_w as f64);
        self.push_history("battery", m.battery_flow_w().0.abs() as f64);
        self.push_history(
            "adapter",
            if m.adapter_measured() {
                m.adapter_power_w as f64
            } else {
                sma.adapter.get() as f64
            },
        );
        self.push_history("software", m.all_procs_power_w as f64);
        let sw_mem_bytes = if m.mem_used_gb > 0.0 {
            m.mem_used_gb as f64 * 1024.0 * 1024.0 * 1024.0
        } else {
            m.all_procs_mem_bytes as f64
        };
        self.push_history("software_mem", sw_mem_bytes);
        self.push_history("software_disk", m.all_procs_disk_bps);
        self.push_history("software_net", m.all_procs_net_bps);
        self.push_history("software_wk", m.all_procs_wakeups_per_sec);

        let procs = active_process_slice_source(m);
        let by_pid: HashMap<i32, &ProcessPower> = procs.iter().map(|p| (p.pid, p)).collect();
        let mut live_pids: HashSet<i32> = HashSet::with_capacity(procs.len());
        let mut live_roots: HashSet<i32> = HashSet::new();
        let mut group_sums: HashMap<i32, (usize, f64, f64, f64, f64, f64)> = HashMap::new();
        let mut group_ep_rates: HashMap<(i32, String), (f64, f64)> = HashMap::new();

        for p in procs {
            live_pids.insert(p.pid);

            let disk_bps = p.disk_read_bps + p.disk_write_bps;
            let net_bps = p.net_rx_bps + p.net_tx_bps;
            let mem_b = if p.alive {
                p.phys_mem_bytes as f64
            } else {
                0.0
            };

            if p.start_abstime != 0 {
                if let Some(&prev_start) = self.proc_starts.get(&p.pid) {
                    if prev_start != 0 && prev_start != p.start_abstime {
                        self.proc_baseline.remove(&p.pid);
                        self.proc_base_res.remove(&p.pid);
                        self.proc_base_disk.remove(&p.pid);
                        self.proc_base_net.remove(&p.pid);
                        self.proc_base_endpoints
                            .retain(|(ep_pid, _), _| *ep_pid != p.pid);
                        self.proc_base_wakeups.remove(&p.pid);
                        self.proc_base_pkg_wakeups.remove(&p.pid);
                        self.proc_base_pageins.remove(&p.pid);
                        if let Some(&slot) = self.proc_slot_by_pid.get(&p.pid) {
                            let main_k = self.proc_slots[slot as usize].main_key;
                            let io_ks = self.proc_slots[slot as usize].io_keys;
                            self.history.remove(main_k);
                            self.labels.remove(main_k);
                            self.inspector_by_key.remove(main_k);
                            for k in io_ks.into_iter().flatten() {
                                self.history.remove(k);
                                self.labels.remove(k);
                                self.inspector_by_key.remove(k);
                            }
                            collapsed.insert(main_k);
                        }
                        self.evict_endpoint_scope(0, p.pid, pinned, collapsed);
                    }
                }
                self.proc_starts.insert(p.pid, p.start_abstime);
            }

            // Skip allocating individual per-PID slots for completely idle background
            // system pool workers (`LegacyImporterHost` × 251, `CGPDFService` × 218)
            // unless the user expanded the pool (`proc_slot_by_pid` already has `p.pid`).
            // Their aggregate RAM/Power/IO is still accumulated into `group_sums` below!
            let skip_idle_child_leaf = p.group_root_pid != 0
                && p.group_root_pid != p.pid
                && p.power_w == 0.0
                && disk_bps == 0.0
                && net_bps == 0.0
                && p.wakeups_per_sec == 0.0
                && p.net_endpoints.is_empty()
                && !self.proc_slot_by_pid.contains_key(&p.pid);

            if !skip_idle_child_leaf {
                let key = self.proc_key_for(p.pid);
                self.push_history_sparse_inner(key, p.power_w as f64, pinned.contains(&key));
                self.push_proc_io_sparse(p.pid, 1, p.disk_read_bps, pinned);
                self.push_proc_io_sparse(p.pid, 2, p.disk_write_bps, pinned);
                self.push_proc_io_sparse(p.pid, 3, p.net_rx_bps, pinned);
                self.push_proc_io_sparse(p.pid, 4, p.net_tx_bps, pinned);
                self.push_proc_io_sparse(p.pid, 5, disk_bps, pinned);
                self.push_proc_io_sparse(p.pid, 6, net_bps, pinned);
                self.push_proc_io_sparse(p.pid, 7, p.wakeups_per_sec, pinned);
                self.push_proc_io_sparse(p.pid, 8, mem_b, pinned);
                self.push_proc_io_sparse(p.pid, 9, p.pcpu_power_w as f64, pinned);
                self.push_proc_io_sparse(p.pid, 10, p.ecpu_power_w as f64, pinned);
                self.push_proc_io_sparse(p.pid, 11, p.gpu_power_w as f64, pinned);
                self.push_proc_io_sparse(p.pid, 17, p.dram_power_w as f64, pinned);
                self.push_proc_io_sparse(p.pid, 12, p.ssd_power_w as f64, pinned);
            }

            self.proc_base_disk.entry(p.pid).or_insert((0, 0));
            self.proc_base_net.entry(p.pid).or_insert((0, 0));
            self.proc_base_wakeups.entry(p.pid).or_insert(0);

            let (root_pid, _) = resolve_slice_group_root(p, &by_pid);
            live_roots.insert(root_pid);
            for (ei, ep) in p.net_endpoints.iter().enumerate() {
                let clean_h = strip_control_chars(&ep.host);
                let (rx_r, tx_r) = if p.alive {
                    (ep.rx_bps, ep.tx_bps)
                } else {
                    (0.0, 0.0)
                };
                let tot_ck = self.net_endpoint_part_key(0, 1, p.pid, 0, ei, &clean_h);
                let rx_ck = self.net_endpoint_part_key(0, 3, p.pid, 0, ei, &clean_h);
                let tx_ck = self.net_endpoint_part_key(0, 5, p.pid, 0, ei, &clean_h);
                self.record_sub_once_per_tick_sparse(tot_ck, rx_r + tx_r, pinned);
                self.record_sub_once_per_tick_sparse(rx_ck, rx_r, pinned);
                self.record_sub_once_per_tick_sparse(tx_ck, tx_r, pinned);
                let ge = group_ep_rates
                    .entry((root_pid, clean_h))
                    .or_insert((0.0, 0.0));
                ge.0 += rx_r;
                ge.1 += tx_r;
            }
            let entry = group_sums
                .entry(root_pid)
                .or_insert((0, 0.0, 0.0, 0.0, 0.0, 0.0));
            entry.0 += 1;
            entry.1 += p.power_w as f64;
            entry.2 += disk_bps;
            entry.3 += net_bps;
            entry.4 += p.wakeups_per_sec;
            entry.5 += mem_b;
        }

        // Record group-level sparkline histories keyed by causal `root_pid`.
        let multi_roots: HashSet<i32> = group_sums
            .iter()
            .filter(|(_, (count, ..))| *count >= 2)
            .map(|(&rpid, _)| rpid)
            .collect();
        for (root_pid, (count, pwr, dsk, net_r, wk, mem_b)) in group_sums {
            if count >= 2 {
                let gp = self.app_group_key(root_pid, 1);
                let gd = self.app_group_key(root_pid, 2);
                let gn = self.app_group_key(root_pid, 3);
                let gw = self.app_group_key(root_pid, 4);
                let gm = self.app_group_key(root_pid, 5);
                self.push_history_sparse_inner(gp, pwr, pinned.contains(&gp));
                self.push_history_sparse_inner(gd, dsk, pinned.contains(&gd));
                self.push_history_sparse_inner(gn, net_r, pinned.contains(&gn));
                self.push_history_sparse_inner(gw, wk, pinned.contains(&gw));
                self.push_history_sparse_inner(gm, mem_b, pinned.contains(&gm));
            }
        }
        for ((root_pid, host), (rx_r, tx_r)) in group_ep_rates {
            if multi_roots.contains(&root_pid) {
                let g_tot_ck = self.net_endpoint_part_key(1, 1, root_pid, 0, 0, &host);
                let g_rx_ck = self.net_endpoint_part_key(1, 3, root_pid, 0, 0, &host);
                let g_tx_ck = self.net_endpoint_part_key(1, 5, root_pid, 0, 0, &host);
                self.record_sub_once_per_tick_sparse(g_tot_ck, rx_r + tx_r, pinned);
                self.record_sub_once_per_tick_sparse(g_rx_ck, rx_r, pinned);
                self.record_sub_once_per_tick_sparse(g_tx_ck, tx_r, pinned);
            }
        }

        // Evict stale group histories AND recycle group/sub/endpoint slots immediately!
        let stale_roots: Vec<i32> = self
            .group_slot_by_root
            .keys()
            .copied()
            .filter(|rpid| !live_roots.contains(rpid))
            .collect();
        for rpid in stale_roots {
            let Some(&gslot) = self.group_slot_by_root.get(&rpid) else {
                continue;
            };
            let gk = self.group_slots[gslot as usize];
            if !gk.iter().any(|k| pinned.contains(k)) {
                self.group_slot_by_root.remove(&rpid);
                self.free_group_slots.push(gslot);
                for k in gk {
                    self.clear_series_key(k, collapsed);
                }
                let stale_subs: Vec<(i32, u32)> = self
                    .sub_slot_by_id
                    .keys()
                    .filter(|(rp, _)| *rp == rpid)
                    .copied()
                    .collect();
                for sub_key in stale_subs {
                    if let Some(&(sslot, _)) = self.sub_slot_by_id.get(&sub_key) {
                        let sks = self.sub_slots[sslot as usize];
                        if !sks.iter().any(|k| pinned.contains(k)) {
                            self.sub_slot_by_id.remove(&sub_key);
                            self.free_sub_slots.push(sslot);
                            for sk in sks {
                                self.clear_series_key(sk, collapsed);
                            }
                        }
                    }
                }
                self.evict_endpoint_scope(1, rpid, pinned, collapsed);
                self.evict_endpoint_scope(2, rpid, pinned, collapsed);
            }
        }

        // Evict exited PIDs AND recycle their process slots back into `free_proc_slots`!
        let stale_pids: Vec<i32> = self
            .proc_base_disk
            .keys()
            .copied()
            .filter(|pid| !live_pids.contains(pid))
            .collect();
        for pid in stale_pids {
            let slot_opt = self.proc_slot_by_pid.get(&pid).copied();
            let is_pinned_pid = slot_opt.is_some_and(|slot| {
                let ps = &self.proc_slots[slot as usize];
                pinned.contains(&ps.main_key)
                    || ps.io_keys.iter().flatten().any(|k| pinned.contains(k))
            });
            if !is_pinned_pid {
                self.proc_starts.remove(&pid);
                self.proc_baseline.remove(&pid);
                self.proc_base_res.remove(&pid);
                self.proc_base_disk.remove(&pid);
                self.proc_base_net.remove(&pid);
                self.proc_base_endpoints
                    .retain(|(ep_pid, _), _| *ep_pid != pid);
                self.proc_base_wakeups.remove(&pid);
                self.proc_base_pkg_wakeups.remove(&pid);
                self.proc_base_pageins.remove(&pid);
                if let Some(slot) = slot_opt {
                    self.proc_slot_by_pid.remove(&pid);
                    self.free_proc_slots.push(slot);
                    let main_k = self.proc_slots[slot as usize].main_key;
                    let io_ks = self.proc_slots[slot as usize].io_keys;
                    self.clear_series_key(main_k, collapsed);
                    for k in io_ks.into_iter().flatten() {
                        self.clear_series_key(k, collapsed);
                    }
                }
                self.evict_endpoint_scope(0, pid, pinned, collapsed);
            }
        }

        // Periodic sweep every 64 ticks (~16 s) to reclaim stale sub-folders,
        // dropped endpoints on long-lived apps, and old `sub_last_seq` entries.
        if self.tick_seq.is_multiple_of(64) {
            self.sweep_stale_dynamic_slots(pinned, collapsed);
        }
    }

    fn clear_series_key(&mut self, k: &'static str, collapsed: &mut HashSet<&'static str>) {
        collapsed.remove(k);
        self.collapsed_seeded.remove(k);
        self.history.remove(k);
        self.current_by_key.remove(k);
        self.prefix_by_key.remove(k);
        self.labels.remove(k);
        self.inspector_by_key.remove(k);
        self.sub_last_seq.remove(k);
        self.parent_of.remove(k);
    }

    fn sweep_stale_dynamic_slots(
        &mut self,
        pinned: &[&'static str],
        collapsed: &mut HashSet<&'static str>,
    ) {
        let cur_seq = self.tick_seq;
        // A series that was last fed longer ago than the history is long has
        // no sample left that a gap could be measured against.
        let history_ticks = self.max_history_len as u64;
        self.sub_last_seq
            .retain(|_, &mut seq| cur_seq.wrapping_sub(seq) <= history_ticks);

        let stale_subs: Vec<(i32, u32)> = self
            .sub_slot_by_id
            .iter()
            .filter(|(_, &(_, seq))| cur_seq.wrapping_sub(seq) > 64)
            .map(|(&k, _)| k)
            .collect();
        for sub_id in stale_subs {
            if let Some(&(sslot, _)) = self.sub_slot_by_id.get(&sub_id) {
                let sks = self.sub_slots[sslot as usize];
                if !sks.iter().any(|k| pinned.contains(k)) {
                    self.sub_slot_by_id.remove(&sub_id);
                    self.free_sub_slots.push(sslot);
                    for sk in sks {
                        self.clear_series_key(sk, collapsed);
                    }
                }
            }
        }

        let stale_eps: Vec<(u8, i32, u32, String)> = self
            .endpoint_slot_by_id
            .iter()
            .filter(|(_, &(_, seq))| cur_seq.wrapping_sub(seq) > 64)
            .map(|(k, _)| k.clone())
            .collect();
        for ep_id in stale_eps {
            if let Some(&(eslot, _)) = self.endpoint_slot_by_id.get(&ep_id) {
                let eks = self.endpoint_slots[eslot as usize];
                if !eks.iter().any(|k| pinned.contains(k)) {
                    self.endpoint_slot_by_id.remove(&ep_id);
                    self.free_endpoint_slots.push(eslot);
                    if let Some(list) = self.endpoint_keys_by_owner.get_mut(&(ep_id.0, ep_id.1)) {
                        list.retain(|(sid, h)| !(*sid == ep_id.2 && *h == ep_id.3));
                        if list.is_empty() {
                            self.endpoint_keys_by_owner.remove(&(ep_id.0, ep_id.1));
                        }
                    }
                    for ek in eks {
                        self.clear_series_key(ek, collapsed);
                    }
                }
            }
        }
    }

    fn ensure_proc_slot(&mut self, pid: i32) -> u32 {
        if let Some(&slot) = self.proc_slot_by_pid.get(&pid) {
            return slot;
        }
        let slot = if let Some(reused) = self.free_proc_slots.pop() {
            reused
        } else {
            let fresh = self.proc_slots.len() as u32;
            let main_key: &'static str = Box::leak(format!("pid.s{fresh}").into_boxed_str());
            self.proc_slots.push(ProcKeySlot {
                main_key,
                io_keys: [None; 18],
            });
            fresh
        };
        self.proc_slot_by_pid.insert(pid, slot);
        slot
    }

    /// The row key process `pid` holds at the moment, if any. Unlike
    /// [`Self::proc_key_for`] this assigns nothing: a process that has been
    /// forgotten has no key, whoever uses its old one now.
    pub fn proc_key_of(&self, pid: i32) -> Option<&'static str> {
        self.proc_slot_by_pid
            .get(&pid)
            .map(|&slot| self.proc_slots[slot as usize].main_key)
    }

    pub fn proc_key_for(&mut self, pid: i32) -> &'static str {
        if pid <= -1000 {
            return self
                .hw_core_keys
                .entry(pid)
                .or_insert_with(|| Box::leak(format!("hwcore.{pid}").into_boxed_str()));
        }
        let slot = self.ensure_proc_slot(pid);
        self.proc_slots[slot as usize].main_key
    }

    pub fn usb_dev_key(&mut self, location_id: u32, fallback_idx: usize, kind: u8) -> &'static str {
        usb_device_key(&mut self.usb_loc_keys, location_id, fallback_idx, kind)
    }

    pub fn proc_sub_key(&mut self, pid: i32, kind: u8) -> &'static str {
        let slot = self.ensure_proc_slot(pid) as usize;
        let idx = (kind as usize).min(17);
        if let Some(existing) = self.proc_slots[slot].io_keys[idx] {
            return existing;
        }
        let tag = proc_io_tag(kind);
        let leaked: &'static str = Box::leak(format!("pio.{tag}.s{slot}").into_boxed_str());
        self.proc_slots[slot].io_keys[idx] = Some(leaked);
        leaked
    }

    pub fn adapter_pdo_key(&mut self, voltage_mv: u32, current_ma: u32) -> &'static str {
        self.adapter_pdo_keys
            .entry((voltage_mv, current_ma))
            .or_insert_with(|| Box::leak(format!("pdo.{voltage_mv}.{current_ma}").into_boxed_str()))
    }

    pub fn app_group_key(&mut self, root_pid: i32, kind: u8) -> &'static str {
        let slot = if let Some(&s) = self.group_slot_by_root.get(&root_pid) {
            s
        } else if let Some(reused) = self.free_group_slots.pop() {
            self.group_slot_by_root.insert(root_pid, reused);
            reused
        } else {
            let fresh = self.group_slots.len() as u32;
            let keys = [
                Box::leak(format!("grp.row.g{fresh}").into_boxed_str()) as &'static str,
                Box::leak(format!("grp.pwr.g{fresh}").into_boxed_str()),
                Box::leak(format!("grp.disk.g{fresh}").into_boxed_str()),
                Box::leak(format!("grp.net.g{fresh}").into_boxed_str()),
                Box::leak(format!("grp.wk.g{fresh}").into_boxed_str()),
                Box::leak(format!("grp.mem.g{fresh}").into_boxed_str()),
            ];
            self.group_slots.push(keys);
            self.group_slot_by_root.insert(root_pid, fresh);
            fresh
        };
        self.group_slots[slot as usize][(kind as usize).min(5)]
    }

    pub fn sub_group_key(&mut self, root_pid: i32, sub_id: u32, kind: u8) -> &'static str {
        let seq = self.tick_seq;
        let slot = if let Some(entry) = self.sub_slot_by_id.get_mut(&(root_pid, sub_id)) {
            entry.1 = seq;
            entry.0
        } else if let Some(reused) = self.free_sub_slots.pop() {
            self.sub_slot_by_id
                .insert((root_pid, sub_id), (reused, seq));
            reused
        } else {
            let fresh = self.sub_slots.len() as u32;
            let keys = [
                Box::leak(format!("grp.row.sub{fresh}").into_boxed_str()) as &'static str,
                Box::leak(format!("grp.pwr.sub{fresh}").into_boxed_str()),
                Box::leak(format!("grp.disk.sub{fresh}").into_boxed_str()),
                Box::leak(format!("grp.net.sub{fresh}").into_boxed_str()),
                Box::leak(format!("grp.wk.sub{fresh}").into_boxed_str()),
                Box::leak(format!("grp.mem.sub{fresh}").into_boxed_str()),
            ];
            self.sub_slots.push(keys);
            self.sub_slot_by_id.insert((root_pid, sub_id), (fresh, seq));
            fresh
        };
        self.sub_slots[slot as usize][(kind as usize).min(5)]
    }

    /// Returns a recycled `&'static str` key for a remote network endpoint row or chart:
    /// `part`: `0` = host row, `1` = host total chart, `2` = rx row, `3` = rx chart,
    /// `4` = tx row, `5` = tx chart.
    pub fn net_endpoint_part_key(
        &mut self,
        scope_kind: u8,
        part: u8,
        id: i32,
        sub_id: u32,
        _idx: usize,
        host: &str,
    ) -> &'static str {
        let seq = self.tick_seq;
        let lookup = (scope_kind, id, sub_id, host.to_string());
        let slot = if let Some(entry) = self.endpoint_slot_by_id.get_mut(&lookup) {
            entry.1 = seq;
            entry.0
        } else {
            let eslot = if let Some(reused) = self.free_endpoint_slots.pop() {
                reused
            } else {
                let fresh = self.endpoint_slots.len() as u32;
                let keys = [
                    Box::leak(format!("nep.row.e{fresh}").into_boxed_str()) as &'static str,
                    Box::leak(format!("nep.tot.e{fresh}").into_boxed_str()),
                    Box::leak(format!("nep.rxr.e{fresh}").into_boxed_str()),
                    Box::leak(format!("nep.rx.e{fresh}").into_boxed_str()),
                    Box::leak(format!("nep.txr.e{fresh}").into_boxed_str()),
                    Box::leak(format!("nep.tx.e{fresh}").into_boxed_str()),
                ];
                self.endpoint_slots.push(keys);
                fresh
            };
            self.endpoint_keys_by_owner
                .entry((scope_kind, id))
                .or_default()
                .push((sub_id, host.to_string()));
            self.endpoint_slot_by_id.insert(lookup, (eslot, seq));
            eslot
        };
        self.endpoint_slots[slot as usize][(part as usize).min(5)]
    }

    fn evict_endpoint_scope(
        &mut self,
        scope_kind: u8,
        id: i32,
        pinned: &[&'static str],
        collapsed: &mut HashSet<&'static str>,
    ) {
        let Some(owned) = self.endpoint_keys_by_owner.remove(&(scope_kind, id)) else {
            return;
        };
        let mut kept = Vec::new();
        for (sub_id, host) in owned {
            let lookup = (scope_kind, id, sub_id, host.clone());
            let Some(&(eslot, _)) = self.endpoint_slot_by_id.get(&lookup) else {
                continue;
            };
            let eks = self.endpoint_slots[eslot as usize];
            if eks.iter().any(|k| pinned.contains(k)) {
                kept.push((sub_id, host));
            } else {
                self.endpoint_slot_by_id.remove(&lookup);
                self.free_endpoint_slots.push(eslot);
                for ek in eks {
                    self.clear_series_key(ek, collapsed);
                }
            }
        }
        if !kept.is_empty() {
            self.endpoint_keys_by_owner.insert((scope_kind, id), kept);
        }
    }

    /// Appends this tick's value of a series that is fed from outside the
    /// per-sample loop over the hardware keys: by the tree builder for
    /// sub-folder rows, and per network endpoint. At most one value per tick.
    ///
    /// Every series shares one time axis: sample `n` from the end is `n`
    /// ticks ago. A series that was not fed for some ticks (its row sat
    /// under a folded parent, or its endpoint carried nothing) therefore
    /// first gets a zero for each tick it missed. Without them the samples
    /// from before and after the gap would stand side by side, and the chart
    /// would show them against a time scale that is wrong for both.
    pub fn record_sub_once_per_tick(&mut self, key: &'static str, val: f64) {
        self.record_tick(key, val, false);
    }

    fn record_sub_once_per_tick_sparse(
        &mut self,
        key: &'static str,
        val: f64,
        pinned: &[&'static str],
    ) {
        self.record_tick(key, val, pinned.contains(&key));
    }

    fn record_tick(&mut self, key: &'static str, val: f64, is_pinned: bool) {
        let now = self.tick_seq;
        let last = self.sub_last_seq.insert(key, now);
        if last == Some(now) {
            return;
        }
        let cap = self.max_history_len;
        match last {
            Some(last) => {
                let missed = now.wrapping_sub(last).saturating_sub(1).min(cap as u64);
                if missed > 0 {
                    if let Some(buf) = self.history.get_mut(key) {
                        let mut all_zero = false;
                        for _ in 0..missed {
                            all_zero = buf.push(0.0, cap);
                        }
                        if all_zero && !is_pinned {
                            self.history.remove(key);
                        }
                    }
                }
            }
            // Not fed within the length of the history (see the sweep): what
            // is left of the series is older than anything a chart shows.
            None => {
                self.history.remove(key);
            }
        }
        self.push_history_sparse_inner(key, val, is_pinned);
    }

    #[cfg(test)]
    pub fn allocated_slot_totals(&self) -> (usize, usize, usize) {
        (
            self.proc_slots.len(),
            self.group_slots.len(),
            self.endpoint_slots.len(),
        )
    }

    #[cfg(test)]
    pub fn active_slot_totals(&self) -> (usize, usize, usize) {
        (
            self.proc_slot_by_pid.len(),
            self.group_slot_by_root.len(),
            self.endpoint_slot_by_id.len(),
        )
    }

    pub fn wh_diff(&self, cur: f64, base: f64) -> f64 {
        (cur - base).max(0.0)
    }

    /// Phase-lag-free VRM/PMIC conversion loss energy: difference between integrated
    /// SMC VRM input rails and integrated SoC package counters over the session window.
    /// Returns `0.0` when SoC rails are incomplete (`rails_unavailable` / `cpu_unavailable`).
    /// VRM / PMIC loss energy of the session: the energy into the regulators
    /// minus the energy of the SoC rails they feed, each integrated first.
    /// (Integrating `max(0, in − soc)` sample by sample instead would count
    /// the phase lag between the two sources as loss.)
    ///
    /// The sampler integrates both sides over the same time, namely while
    /// the loss can be told at all (`Metrics::vrm_loss_known`), so the result
    /// does not depend on what the flags say at this moment and never
    /// includes the energy of rails that were not measured.
    pub fn vrm_loss_wh(&self, m: &Metrics) -> f64 {
        let c = &m.cumulative;
        let b = &self.baseline;
        let vrm_in = self.wh_diff(c.vrm_input_wh, b.vrm_input_wh);
        let soc = self.wh_diff(c.vrm_soc_wh, b.vrm_soc_wh);
        (vrm_in - soc).max(0.0)
    }

    /// The share of [`Self::vrm_loss_wh`] modelled for one stage: the loss
    /// split by how much of the input energy went through that stage. The
    /// stages therefore add up to the loss exactly. `stage_wh` picks the
    /// stage's input energy out of the totals.
    pub fn vrm_stage_loss_wh(&self, m: &Metrics, stage_wh: fn(&CumulativeTotals) -> f64) -> f64 {
        let vrm_in = self.wh_diff(m.cumulative.vrm_input_wh, self.baseline.vrm_input_wh);
        if vrm_in <= 0.0 {
            return 0.0;
        }
        let stage_in = self.wh_diff(stage_wh(&m.cumulative), stage_wh(&self.baseline));
        self.vrm_loss_wh(m) * (stage_in / vrm_in).clamp(0.0, 1.0)
    }

    pub fn bytes_diff(&self, cur: u64, base: u64) -> f64 {
        cur.saturating_sub(base) as f64
    }
}

/// Resolves the causal process-tree root `(root_pid, display_name)` for `p`.
/// Uses `ProcessTracker`'s full-table `ppid` walk (`p.group_root_pid`) when
/// present, falling back to walking `p.ppid` within `by_pid` for synthetic
/// `ProcessPower` test fixtures.
pub fn resolve_slice_group_root(
    p: &ProcessPower,
    by_pid: &HashMap<i32, &ProcessPower>,
) -> (i32, String) {
    if p.group_root_pid != 0 {
        let raw = if p.group_root_name.is_empty() {
            &p.name
        } else {
            &p.group_root_name
        };
        let clean = strip_control_chars(raw);
        return (p.group_root_pid, app_group_name(&clean).to_string());
    }
    if is_session_boundary(&p.name) {
        return (p.pid, strip_control_chars(&p.name));
    }
    let self_pid = std::process::id() as i32;
    let mut cur = p;
    let mut visited = [0i32; 16];
    let mut depth = 0usize;
    while cur.ppid > 1 && depth < visited.len() {
        if cur.pid == self_pid || cur.ppid == cur.pid || visited[..depth].contains(&cur.ppid) {
            break;
        }
        let Some(&parent) = by_pid.get(&cur.ppid) else {
            break;
        };
        if is_session_boundary(&parent.name) {
            break;
        }
        visited[depth] = cur.pid;
        depth += 1;
        cur = parent;
    }
    let clean = strip_control_chars(&cur.name);
    (cur.pid, app_group_name(&clean).to_string())
}

pub fn active_process_slice_source(m: &Metrics) -> &[ProcessPower] {
    if !m.process_candidates.is_empty() {
        &m.process_candidates
    } else {
        &m.top_processes
    }
}

pub fn fan_key(index: usize) -> &'static str {
    const KEYS: [&str; 8] = [
        "fan0", "fan1", "fan2", "fan3", "fan4", "fan5", "fan6", "fan7",
    ];
    KEYS.get(index).copied().unwrap_or("fan0")
}

pub fn usb_key(index: usize) -> &'static str {
    const KEYS: [&str; 16] = [
        "usb0", "usb1", "usb2", "usb3", "usb4", "usb5", "usb6", "usb7", "usb8", "usb9", "usb10",
        "usb11", "usb12", "usb13", "usb14", "usb15",
    ];
    KEYS.get(index).copied().unwrap_or("usb0")
}

pub fn usb_port_key(port_index: u32) -> &'static str {
    const KEYS: [&str; 16] = [
        "usbport0",
        "usbport1",
        "usbport2",
        "usbport3",
        "usbport4",
        "usbport5",
        "usbport6",
        "usbport7",
        "usbport8",
        "usbport9",
        "usbport10",
        "usbport11",
        "usbport12",
        "usbport13",
        "usbport14",
        "usbport15",
    ];
    KEYS.get(port_index as usize).copied().unwrap_or("usbport0")
}

fn usb_device_key(
    cache: &mut HashMap<(u32, u8), &'static str>,
    location_id: u32,
    fallback_idx: usize,
    kind: u8,
) -> &'static str {
    if location_id == 0 {
        return match kind {
            0 => usb_key(fallback_idx),
            1 => cache
                .entry((fallback_idx as u32, 11))
                .or_insert_with(|| Box::leak(format!("usb_r.idx{fallback_idx}").into_boxed_str())),
            _ => cache
                .entry((fallback_idx as u32, 12))
                .or_insert_with(|| Box::leak(format!("usb_w.idx{fallback_idx}").into_boxed_str())),
        };
    }
    cache.entry((location_id, kind)).or_insert_with(|| {
        let s = match kind {
            0 => format!("usbloc.{location_id:08x}"),
            1 => format!("usb_r.{location_id:08x}"),
            _ => format!("usb_w.{location_id:08x}"),
        };
        Box::leak(s.into_boxed_str())
    })
}

pub fn bt_dev_key(index: usize) -> &'static str {
    const KEYS: [&str; 16] = [
        "bt_dev0", "bt_dev1", "bt_dev2", "bt_dev3", "bt_dev4", "bt_dev5", "bt_dev6", "bt_dev7",
        "bt_dev8", "bt_dev9", "bt_dev10", "bt_dev11", "bt_dev12", "bt_dev13", "bt_dev14",
        "bt_dev15",
    ];
    KEYS.get(index).copied().unwrap_or("bt_dev0")
}

fn proc_io_tag(kind: u8) -> &'static str {
    match kind {
        1 => "dr",
        2 => "dw",
        3 => "rx",
        4 => "tx",
        5 => "disk",
        6 => "net",
        7 => "wk",
        8 => "mem",
        9 => "pcpu",
        10 => "ecpu",
        11 => "gpu",
        12 => "ssd",
        13 => "pkmem",
        14 => "pgins",
        15 => "wintr",
        17 => "dram",
        _ => "wpkg",
    }
}
