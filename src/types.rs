#![forbid(unsafe_code)]

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Metrics {
    pub soc: SocPower,
    pub battery: BatteryInfo,
    pub adapter: AdapterInfo,
    pub display: DisplayInfo,
    pub keyboard: KeyboardInfo,
    pub audio: AudioInfo,
    pub network: NetworkInfo,
    pub disk: DiskInfo,
    pub ssd_power_w: f32,
    pub usb_devices: Vec<UsbDevice>,
    pub ethernet: EthernetInfo,
    pub eth_network: NetworkInfo,
    pub wifi: WifiInfo,
    pub wifi_network: NetworkInfo,
    pub bluetooth_devices: Vec<BluetoothDevice>,
    pub bluetooth_power_w: f32,
    pub power_assertions: Vec<PowerAssertion>,
    pub top_processes: Vec<ProcessPower>,
    /// Union of top processes by cumulative energy, current power, and memory
    /// footprint for TUI slice switching without altering the `--json` contract.
    /// Wrapped in `Arc` so `sampler.snapshot()` is O(1) instead of cloning 1,500+
    /// `ProcessPower` records on the UI thread every tick.
    #[serde(skip)]
    pub process_candidates: std::sync::Arc<Vec<ProcessPower>>,
    /// Count of processes whose `proc_pid_rusage` returned `EPERM` (other UIDs
    /// when running without root).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub unreadable_process_count: u32,
    pub all_procs_power_w: f32,
    pub all_procs_energy_mj: f64,
    #[serde(skip)]
    pub all_procs_disk_bps: f64,
    #[serde(skip)]
    pub all_procs_disk_bytes: u64,
    #[serde(skip)]
    pub all_procs_net_bps: f64,
    #[serde(skip)]
    pub all_procs_net_bytes: u64,
    #[serde(skip)]
    pub all_procs_wakeups_per_sec: f64,
    #[serde(skip)]
    pub all_procs_wakeups: u64,
    #[serde(skip)]
    pub all_procs_mem_bytes: u64,
    #[serde(skip)]
    pub all_procs_mem_delta_bps: f64,
    #[serde(skip)]
    pub thermal_pressure: ThermalPressure,
    #[serde(skip)]
    pub mem_pressure: MemPressure,
    #[serde(skip)]
    pub swap_in_bps: f64,
    #[serde(skip)]
    pub swap_out_bps: f64,
    #[serde(skip)]
    pub smc_rails: SmcRails,
    /// Which power sensors the SMC of this Mac has, so that a reading of 0 W
    /// can be told from a sensor that does not exist.
    #[serde(skip)]
    pub smc: SmcSensors,
    /// Which sources have run at least once (see [`PublishedSources`]).
    #[serde(skip)]
    pub published: PublishedSources,
    /// For the fields whose zero (or empty list) does not say it: whether
    /// the value is a reading. Filled in by `Sampler::snapshot`; a `Metrics`
    /// built by hand gets it from [`Metrics::source_states`].
    pub sources: SourceStates,
    pub fans: Vec<FanInfo>,
    pub temperatures: Vec<TempSensor>,
    pub sys_power_w: f32,
    pub backlight_power_w: f32,
    pub adapter_power_w: f32,
    pub wifi_power_w: f32,
    pub usb_power_smc_w: f32,
    pub usb_power_out_w: f32,
    pub usb_power_per_port: Vec<UsbPortPower>,
    pub gpu_cores: u32,
    pub dram_gb: u32,
    pub mem_used_gb: f32,
    pub cpu_usage_pct: Vec<f32>,
    pub ssd_model: String,
    /// Marketing names of the two CPU tiers as `[ecpu_*, pcpu_*]`:
    /// `["Efficiency", "Performance"]` on most chips, `["Performance",
    /// "Super"]` on M5 Pro/Max (field names keep their historical e/p prefix).
    pub cpu_tier_names: Vec<String>,
    /// For each logical CPU (same index as `cpu_usage_pct`): whether it is one
    /// of the `pcpu_cluster` cores. Logical CPU order is chip-specific; empty
    /// when the device tree couldn't be read.
    pub cpu_high_tier: Vec<bool>,
    /// Monotonic cumulative energy (Wh) and I/O byte counters integrated at the
    /// native sampling rate of each hardware source so stretching UI refresh
    /// never drops or aliases samples.
    #[serde(skip)]
    pub cumulative: CumulativeTotals,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default)]
pub struct CumulativeTotals {
    pub ecpu_wh: f64,
    pub pcpu_wh: f64,
    pub cpu_wh: f64,
    pub ecpu_cores_wh: Vec<f64>,
    pub pcpu_cores_wh: Vec<f64>,
    pub gpu_wh: f64,
    pub ane_wh: f64,
    pub ane_parts_wh: Vec<f64>,
    pub dram_wh: f64,
    pub gpu_sram_wh: f64,
    pub isp_wh: f64,
    pub display_soc_wh: f64,
    pub display_ext_wh: f64,
    pub pcie_wh: f64,
    pub media_wh: f64,
    pub fabric_wh: f64,
    pub ssd_wh: f64,
    pub display_est_wh: f64,
    pub backlight_wh: f64,
    pub keyboard_wh: f64,
    pub keyboard_smc_wh: f64,
    pub audio_wh: f64,
    pub audio_smc_wh: f64,
    pub fans_wh: f64,
    pub fans_smc_wh: f64,
    pub per_fan_wh: Vec<f64>,
    pub per_fan_smc_wh: Vec<f64>,
    pub ssd_smc_wh: f64,
    pub ssd_bank0_wh: f64,
    pub ssd_bank1_wh: f64,
    /// Energy into the VRM / PMIC stages, integrated only while the VRM loss
    /// can be told ([`Metrics::vrm_loss_known`]).
    pub vrm_input_wh: f64,
    /// Energy of all SoC rails ([`Self::soc_all_wh`]) over that same time.
    /// The VRM loss of a session is the difference of the two, taken after
    /// integrating: the difference of two rectified samples would be biased.
    pub vrm_soc_wh: f64,
    /// Input energy of each stage, over the same time as `vrm_input_wh` (of
    /// which they are the parts). A stage has no loss sensor of its own; its
    /// share of the loss is modelled as its share of the input.
    pub vrm_psvr_wh: f64,
    pub vrm_3v8_wh: f64,
    pub vrm_ppmc_wh: f64,
    pub vrm_ppsc_wh: f64,
    pub rail_5v_io_wh: f64,
    pub wifi_smc_wh: f64,
    pub wifi_est_wh: f64,
    pub usb_smc_wh: f64,
    /// Energy the USB-C ports sourced, by the port controllers' own power
    /// readings (`usb_power_out_w`): the measured USB energy of a Mac without
    /// a `PUSB` rail.
    pub usb_out_wh: f64,
    pub bluetooth_wh: f64,
    pub sys_wh: f64,
    /// Energy that left the battery and energy that entered it, each by the
    /// sign of the gauge's current (not by whether an adapter is attached).
    pub battery_drained_wh: f64,
    pub battery_charged_wh: f64,
    pub adapter_smc_wh: f64,
    pub eth_down_bytes: u64,
    pub eth_up_bytes: u64,
    pub wifi_down_bytes: u64,
    pub wifi_up_bytes: u64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    /// Cumulative Wh per USB device keyed by `location_id`.
    pub usb_device_wh: std::collections::HashMap<u32, f64>,
    /// Data rates `(read_bps, write_bps)` per USB device keyed by `location_id`.
    pub usb_device_rates: std::collections::HashMap<u32, (f64, f64)>,
    /// Cumulative Wh per unidentified sourcing USB port keyed by `port_index`.
    pub usb_port_wh: std::collections::HashMap<u32, f64>,
}

impl CumulativeTotals {
    /// Energy of every rail in `SocPower::total_w`, the same terms as
    /// `SocPower::compute_total`.
    pub fn soc_all_wh(&self) -> f64 {
        self.cpu_wh
            + self.gpu_wh
            + self.ane_wh
            + self.dram_wh
            + self.gpu_sram_wh
            + self.isp_wh
            + self.display_soc_wh
            + self.display_ext_wh
            + self.pcie_wh
            + self.media_wh
            + self.fabric_wh
    }

    /// Adds `amount` to slot `index` of a per-item total (one per core, fan
    /// or ANE part), growing the list when the item is new. The list never
    /// shrinks: an item missing from one sample (a fan whose read failed)
    /// keeps what it has accumulated.
    pub fn add_to_slot(slots: &mut Vec<f64>, index: usize, amount: f64) {
        if slots.len() <= index {
            slots.resize(index + 1, 0.0);
        }
        slots[index] += amount;
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CpuCluster {
    pub name: String,
    pub total_w: f32,
    pub cores: Vec<CpuCore>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CpuCore {
    pub name: String,
    pub watts: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SocPower {
    pub cpu_w: f32,
    pub ecpu_clusters: Vec<CpuCluster>,
    pub pcpu_cluster: CpuCluster,
    pub gpu_w: f32,
    pub gpu_util_device: u32,
    pub gpu_util_renderer: u32,
    pub gpu_util_tiler: u32,
    pub ane_w: f32,
    pub ane_parts: Vec<(String, f32)>,
    pub dram_w: f32,
    pub gpu_sram_w: f32,
    pub isp_w: f32,
    pub display_soc_w: f32,
    pub display_ext_w: f32,
    pub pcie_w: f32,
    pub media_w: f32,
    pub fabric_w: f32,
    pub total_w: f32,
    pub ecpu_freq_mhz: u32,
    pub pcpu_freq_mhz: u32,
    pub gpu_freq_mhz: u32,
    /// The OS withholds live "Energy Model" counters from unentitled readers
    /// (macOS 27+), so the CPU figures below come from CLPC energy counters,
    /// PMP power histograms and DVFS residency instead.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub energy_model_gated: bool,
    /// Per-core watts are estimated: the cores' share of the cluster's power
    /// (the part the Energy Model books to cores rather than to the cluster's
    /// shared logic and SRAM) divided by each core's V²·f-weighted residency.
    /// As with a live Energy Model, cores add up to less than their cluster.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cores_estimated: bool,
    /// Cluster totals are estimated (CPU total divided by PMP histograms or
    /// residency) rather than read from a per-cluster energy counter.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clusters_estimated: bool,
    /// `cpu_w` is estimated from PMP power histograms rather than read from an
    /// energy counter.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cpu_estimated: bool,
    /// No live source for CPU power exists on this system; CPU figures are 0.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cpu_unavailable: bool,
    /// GPU SRAM, ISP, media and display-controller power have no live source
    /// of their own; `fabric_w` holds them together with the fabric rails
    /// (package total minus everything measured separately).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rails_merged: bool,
    /// ANE, DRAM, fabric and the other non-CPU/GPU rails have no live source
    /// (no CLPC counters for this driver / macOS version); they read 0 and
    /// `total_w` covers CPU + GPU only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rails_unavailable: bool,
}

impl SocPower {
    pub fn compute_total(&mut self) {
        self.total_w = self.cpu_w
            + self.gpu_w
            + self.ane_w
            + self.dram_w
            + self.gpu_sram_w
            + self.isp_w
            + self.display_soc_w
            + self.display_ext_w
            + self.pcie_w
            + self.media_w
            + self.fabric_w;
    }

    pub fn ecpu_total_w(&self) -> f32 {
        self.ecpu_clusters.iter().map(|c| c.total_w).sum()
    }

    pub fn pcpu_total_w(&self) -> f32 {
        self.pcpu_cluster.total_w
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BatteryInfo {
    pub present: bool,
    pub charging: bool,
    pub voltage_mv: f64,
    pub amperage_ma: f64,
    pub drain_w: f64,
    pub capacity_wh: f64,
    pub current_capacity: i64,
    pub max_capacity: i64,
    pub percent: f64,
    pub time_remaining_min: i64,
    pub external_connected: bool,
    pub temperature_c: f64,
    pub cycle_count: i64,
    pub design_capacity_mah: f64,
    pub max_capacity_mah: f64,
    pub health_pct: f64,
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct AdapterPdo {
    pub index: u32,
    pub voltage_mv: u32,
    pub current_ma: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AdapterInfo {
    pub connected: bool,
    pub watts: u32,
    pub voltage_mv: u32,
    pub current_ma: u32,
    pub is_wireless: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_pdo_index: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pdos: Vec<AdapterPdo>,
}

impl AdapterInfo {
    /// Returns `(voltage_mv, current_ma)` of the currently negotiated PDO profile.
    pub fn active_pdo(&self) -> Option<(u32, u32)> {
        if !self.connected {
            return None;
        }
        if let Some(act_idx) = self.active_pdo_index {
            if let Some(p) = self.pdos.iter().find(|p| p.index == act_idx) {
                return Some((p.voltage_mv, p.current_ma));
            }
        }
        if !self.pdos.is_empty() && self.voltage_mv > 0 {
            if let Some(p) = self
                .pdos
                .iter()
                .filter(|p| p.voltage_mv == self.voltage_mv)
                .min_by_key(|p| p.current_ma.abs_diff(self.current_ma))
            {
                return Some((p.voltage_mv, p.current_ma));
            }
        }
        if self.voltage_mv > 0 && self.current_ma > 0 {
            return Some((self.voltage_mv, self.current_ma));
        }
        None
    }
}

/// System-wide thermal pressure published by macOS via Darwin notify
/// (`com.apple.system.thermalpressurelevel`).
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub enum ThermalPressure {
    #[default]
    Nominal,
    Fair,
    Serious,
    Critical,
}

impl ThermalPressure {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Nominal => None,
            Self::Fair => Some("Thermal: Fair"),
            Self::Serious => Some("Thermal: Serious"),
            Self::Critical => Some("Thermal: Critical"),
        }
    }
}

/// System-wide VM memory pressure (`kern.memorystatus_vm_pressure_level`).
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub enum MemPressure {
    #[default]
    Normal,
    Warn,
    Critical,
}

impl MemPressure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Warn => "Warn",
            Self::Critical => "Critical",
        }
    }
}

/// Static class of a display panel, derived from peak luminance.
/// Set once at startup; doesn't change at runtime.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub enum PanelClass {
    /// No HDR pipeline; ≤500 nits typical (Air, base 13" MBP, most external panels).
    #[default]
    Sdr,
    /// HDR-capable but not Apple flagship XDR; 501–999 nits typical.
    Hdr,
    /// Apple XDR mini-LED panel; ≥1000 nits peak (14"/16" MBP Pro/Max, Pro Display XDR).
    Xdr,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DisplayInfo {
    pub brightness_pct: f32,
    pub nits: f32,
    /// Peak (calibrated) panel nits — corresponds to `BrightnessMilliNits.max`.
    /// Static; reflects panel hardware capability, not current state.
    pub max_nits: f32,
    pub estimated_power_w: f32,
    pub available: bool,
    pub width_px: u32,
    pub height_px: u32,
    pub diagonal_inches: f32,
    /// Static panel classification derived from `max_nits` thresholds.
    pub panel_class: PanelClass,
    /// Current refresh rate in Hz (e.g. 60.0, 120.0, fractional ProMotion values).
    pub refresh_hz: f32,
    /// True if the panel supports ProMotion (variable refresh up to ~120Hz).
    pub supports_promotion: bool,
    /// HDR pipeline currently engaged — content on screen requesting EDR boost.
    /// Derived from AppleARMBacklight `DPB factor` IOReport channel:
    /// `factor > 1.05` (raw value > ~68813 in 16.16 fixed-point).
    pub hdr_active: bool,
    /// Raw `DPB factor` value as 16.16 fixed-point divided to a float (1.0 = no boost).
    pub dpb_factor: f32,
    /// Panel-side Maximum Image Energy throttling factor (`1.0` = unthrottled).
    #[serde(skip)]
    pub mie_factor: f32,
    /// User-selected Reference Mode name (e.g. "Apple Display (P3-600 nits)",
    /// "HDR Video (P3-ST 2084)", "Photography (P3-D65)"). Updates dynamically
    /// when the user changes the preset in System Settings → Displays. Empty
    /// when the API isn't available (some macOS versions or display types).
    pub preset_name: String,
    /// Peak SDR luminance allowed by the active preset (nits).
    pub preset_max_sdr_nits: f32,
    /// Peak HDR luminance allowed by the active preset (nits). Equals
    /// `preset_max_sdr_nits` for SDR-only presets like "P3-600".
    pub preset_max_hdr_nits: f32,
    /// Maximum EDR headroom permitted by the active preset (1.0 means no HDR
    /// boost in this mode; e.g. 5.0 in "P3-600", up to 16.0 in "HDR Video").
    pub preset_max_edr_headroom: f32,
    /// Peak nits the active Reference Mode can reach (the "marketing" cap from
    /// the preset name — 600 in "P3-600", 1600 in "P3-1600 nits", etc.).
    /// Defaults to `preset_max_hdr_nits` if available, otherwise SDR cap.
    /// This is what gets displayed as the "max" in `current/peak nits`.
    pub peak_nits: f32,
    /// Luminance the built-in panel is driven at, in nits, read from
    /// `IOMFBBrightnessLevel` (16.16 fixed-point nits) of the built-in panel's
    /// framebuffer. Unlike `nits` it follows auto-brightness, and it is 0
    /// while the display sleeps if the driver publishes 0 then. `None` (JSON
    /// `null`) when no built-in panel publishes a level (external main
    /// display, virtual machine) or the reading is implausible (negative, not
    /// finite, or above twice `max_nits`).
    pub panel_nits: Option<f32>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct KeyboardInfo {
    pub brightness_pct: f32,
    pub estimated_power_w: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudioInfo {
    pub volume_pct: Option<f32>,
    pub muted: bool,
    pub device_active: bool,
    pub playing: bool,
    pub estimated_power_w: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NetworkInfo {
    pub bytes_in_per_sec: f64,
    pub bytes_out_per_sec: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EthernetInfo {
    pub connected: bool,
    pub interface_name: String,
    pub link_speed_mbps: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DiskInfo {
    pub read_bytes_per_sec: f64,
    pub write_bytes_per_sec: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UsbPortPower {
    pub port_index: u32,
    pub power_w: f32,
    pub location_id: u32,
    /// True when the port controller reports the Mac is actively sourcing power
    /// out of this port (PortControllerInfo FetStatus high bit). This is the
    /// authoritative presence signal: PowerOutDetails transiently drops a port
    /// during USB-PD renegotiation, but the controller keeps reporting it, so
    /// we surface the port whenever it is sourcing — even at zero measured W.
    pub sourcing: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UsbDevice {
    pub name: String,
    pub vendor_id: u32,
    pub product_id: u32,
    pub power_ma: Option<u32>,
    pub speed: u32,
    pub location_id: u32,
    pub parent_location_id: u32,
    pub bytes_read: u64,
    pub bytes_written: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WifiInfo {
    pub connected: bool,
    pub interface_name: String,
    pub ssid: String,
    pub rssi_dbm: i32,
    pub noise_dbm: i32,
    pub tx_rate_mbps: f32,
    pub phy_mode: String,
    pub channel: String,
    pub estimated_power_w: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BluetoothDevice {
    pub name: String,
    pub minor_type: String,
    pub connected: bool,
    pub batteries: Vec<(String, String)>, // e.g. [("Left", "93%"), ("Right", "100%"), ("Case", "7%")]
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PowerAssertion {
    pub name: String,
    pub assertion_type: String,
    pub pid: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmcRails {
    /// High-side SoC buck VRM input (`PSVR`, watts).
    pub soc_vrm_w: f32,
    /// 3.8V main feeder / MVR rail (`P3F2` / `PMVC` / `PMVR`, watts).
    pub mvr_3v8_w: f32,
    /// The primary PMIC is fed by the 3.8 V rail (`PMVR` / `PPMR` Macs):
    /// `mvr_3v8_w` then holds only what the rail delivers past that PMIC.
    pub pmic_behind_3v8: bool,
    /// Primary / Master PMIC input (`PPMC` / `PPMR`, watts).
    pub pmic_master_w: f32,
    /// Secondary / Slave PMIC input (`PPSC`, watts).
    pub pmic_slave_w: f32,
    /// Total measured VRM/PMIC input feeding SoC.
    pub vrm_input_w: f32,
    /// Dual-bank NAND SSD rails (`PHCR + PH0R`, `PHDR + PH1R`, or `PSDR`, watts).
    pub ssd_bank0_w: f32,
    pub ssd_bank1_w: f32,
    pub ssd_rail_w: f32,
    /// 5V system board rail (`P5SR` / `PO5R`, watts).
    pub rail_5v_w: f32,
    /// Measured keyboard backlight rail (`PFLR` / `PKBC`), `Some` when sensor exists.
    pub keyboard_rail_w: Option<f32>,
    /// Measured speaker amplifier rails (`PALR + PARR`), `Some` when sensors exist.
    pub audio_rail_w: Option<f32>,
}

/// The sources whose first result cannot be told from "not read yet" by
/// looking at it: a display at 0 % brightness, a keyboard backlight that is
/// off and silent audio are what the snapshot holds before they were ever
/// read. Each flag is set when its source has run once, whatever it found.
/// (The other sources show it themselves: `SmcSensors::sampled`, a SoC with
/// clusters, a CPU usage list that is not empty.)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PublishedSources {
    pub display: bool,
    pub keyboard: bool,
    pub audio: bool,
}

/// What the SMC of this Mac offers, taken from its key table rather than from
/// what the keys read at the moment: a backlight that is off and a Mac without
/// a backlight sensor both read 0 W, and only the first is a measurement.
///
/// A [`Metrics`] built by hand leaves all of this `false`. The accessors below
/// therefore also accept a reading above zero as proof that its sensor exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmcSensors {
    /// The SMC thread has published its first reading. Until then an empty
    /// fan list means "not read yet", afterwards "this Mac has no fans".
    pub sampled: bool,
    /// The search for temperature keys has finished. Until then an empty
    /// temperature list means "still looking".
    pub temps_discovered: bool,
    /// The SMC could not be opened (virtual machine, sandbox): nothing will
    /// be read from it for as long as this process runs.
    pub unavailable: bool,
    /// `PSTR`, the power of the whole system.
    pub system: bool,
    /// `PBwo`, `PDBR` or `PBLR`, the display backlight.
    pub backlight: bool,
    /// `PDTR`, the power adapter.
    pub adapter: bool,
    /// `wiPm`, the Wi-Fi module.
    pub wifi: bool,
    /// `PUSB`, the USB ports.
    pub usb: bool,
    /// The NAND rails (`PHCR`/`PH0R`, `PHDR`/`PH1R`) or `PSDR`.
    pub ssd: bool,
}

/// What stands behind a field of [`Metrics`], for a consumer that cannot
/// tell from the value: `0.0` is what a sensor that reads zero, a sensor
/// this Mac does not have and a sensor not read yet all look like.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceState {
    /// Not read yet: the first snapshots are taken while the sources start.
    #[default]
    Pending,
    /// The source exists and has been read: the value is a reading, also
    /// when it is zero or an empty list.
    Ok,
    /// This Mac has no such source, or it cannot be opened (a virtual
    /// machine, a sandbox): the value is a placeholder and stays one.
    Absent,
}

/// [`SourceState`] of the fields of [`Metrics`] that need one, under the
/// names of those fields. In `--json` this is the object `sources`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SourceStates {
    /// `soc`: IOReport. The finer flags (`cpu_unavailable`,
    /// `rails_unavailable`, the `*_estimated` ones) are in `soc` itself.
    pub soc: SourceState,
    /// SMC `PSTR`.
    pub sys_power_w: SourceState,
    /// SMC `PBwo` / `PDBR` / `PBLR`.
    pub backlight_power_w: SourceState,
    /// SMC `PDTR`.
    pub adapter_power_w: SourceState,
    /// SMC `wiPm`.
    pub wifi_power_w: SourceState,
    /// SMC `PUSB`.
    pub usb_power_smc_w: SourceState,
    /// `ok` with an empty list: a Mac without fans.
    pub fans: SourceState,
    /// `ok` once the search for temperature keys has finished.
    pub temperatures: SourceState,
    pub display: SourceState,
    pub keyboard: SourceState,
    pub audio: SourceState,
}

impl Metrics {
    /// [`SourceStates`] as they follow from the rest of this snapshot.
    pub fn source_states(&self) -> SourceStates {
        let smc = self.smc;
        // Whatever the SMC is asked for: nothing while it cannot be opened,
        // nothing yet before its first reading.
        let smc_state = |ready: bool, present: bool| {
            if smc.unavailable {
                SourceState::Absent
            } else if !ready {
                SourceState::Pending
            } else if present {
                SourceState::Ok
            } else {
                SourceState::Absent
            }
        };
        let sensor = |present: bool| smc_state(smc.sampled, present);
        let once = |published: bool| {
            if published {
                SourceState::Ok
            } else {
                SourceState::Pending
            }
        };
        let soc = if self.soc.total_w > 0.0 || !self.soc.ecpu_clusters.is_empty() {
            SourceState::Ok
        } else if self.soc.cpu_unavailable && self.soc.rails_unavailable {
            SourceState::Absent
        } else {
            SourceState::Pending
        };
        SourceStates {
            soc,
            sys_power_w: sensor(smc.system),
            backlight_power_w: sensor(smc.backlight),
            adapter_power_w: sensor(smc.adapter),
            wifi_power_w: sensor(smc.wifi),
            usb_power_smc_w: sensor(smc.usb),
            fans: sensor(true),
            temperatures: smc_state(smc.temps_discovered, true),
            display: once(self.published.display),
            keyboard: once(self.published.keyboard),
            audio: once(self.published.audio),
        }
    }

    /// Whether the VRM loss can be told from the readings: the SoC has
    /// published, and `soc.total_w` covers every rail the VRM feeds. With gated
    /// rails (`rails_unavailable` / `cpu_unavailable`, e.g. a brand-new SoC
    /// running on PMP + AGX before CLPC hashes exist) the difference would
    /// book unmeasured DRAM/ANE/Fabric power as VRM heat.
    ///
    /// The sampler integrates the VRM input energy under the same condition,
    /// so the energy and the power of the loss always cover the same time.
    pub fn vrm_loss_known(&self) -> bool {
        (self.soc.total_w > 0.0 || !self.soc.ecpu_clusters.is_empty())
            && !self.soc.rails_unavailable
            && !self.soc.cpu_unavailable
    }

    /// Net VRM / PMIC conversion & SoC board-rail watts outside `soc.total_w`;
    /// `0.0` while [`Self::vrm_loss_known`] does not hold.
    pub fn vrm_loss_w(&self) -> f32 {
        if !self.vrm_loss_known() {
            return 0.0;
        }
        (self.smc_rails.vrm_input_w - self.soc.total_w).max(0.0)
    }

    /// SSD power and whether it is measured. A Mac with NAND rails keeps its
    /// measured value when they read 0 W.
    pub fn effective_ssd_w(&self) -> (f32, bool) {
        if self.smc.ssd || self.smc_rails.ssd_rail_w > 0.0 {
            (self.smc_rails.ssd_rail_w, true)
        } else {
            (self.ssd_power_w, false)
        }
    }

    /// Whether the backlight power is an SMC reading (`backlight_power_w`)
    /// rather than the brightness model.
    pub fn backlight_measured(&self) -> bool {
        self.smc.backlight || self.backlight_power_w > 0.0
    }

    /// Whether the adapter power is an SMC reading (`adapter_power_w`).
    pub fn adapter_measured(&self) -> bool {
        self.smc.adapter || self.adapter_power_w > 0.0
    }

    /// Whether the Wi-Fi power is an SMC reading (`wifi_power_w`) rather than
    /// the link model.
    pub fn wifi_measured(&self) -> bool {
        self.smc.wifi || self.wifi_power_w > 0.0
    }

    /// Whether the total USB power is an SMC reading (`usb_power_smc_w`).
    pub fn usb_rail_measured(&self) -> bool {
        self.smc.usb || self.usb_power_smc_w > 0.0
    }

    /// Power leaving the battery (positive) or entering it (negative) as the
    /// TUI shows it, and whether that is the gauge's own reading.
    ///
    /// `battery.drain_w` is the gauge's V × I. The gauge publishes a new
    /// reading rarely (measured on an M5 Max: once a minute on its adapter;
    /// on battery two readings 17 s apart, then none for over 46 s), so
    /// while the Mac runs on its battery the display follows the SMC system
    /// power: with no adapter attached the battery supplies all of it. That
    /// is a model of the battery's draw, not a reading of it, and is marked
    /// as an estimate. Session energy and `--json` keep the gauge reading.
    pub fn battery_flow_w(&self) -> (f32, bool) {
        if self.battery.present
            && !self.battery.external_connected
            && self.smc.system
            && self.sys_power_w > 0.0
        {
            (self.sys_power_w, false)
        } else {
            (self.battery.drain_w as f32, true)
        }
    }

    /// Whether the battery is shown as draining: power leaves it, or nothing
    /// flows and no adapter is attached. The direction of the flow decides,
    /// not the adapter: a battery can discharge on its adapter.
    pub fn battery_discharging(&self) -> bool {
        let (flow_w, _) = self.battery_flow_w();
        flow_w > 0.0 || (flow_w == 0.0 && !self.battery.external_connected)
    }

    pub fn effective_keyboard_w(&self) -> (f32, bool) {
        match self.smc_rails.keyboard_rail_w {
            Some(w) => (w, true),
            None => (self.keyboard.estimated_power_w, false),
        }
    }

    pub fn effective_audio_w(&self) -> (f32, bool) {
        match self.smc_rails.audio_rail_w {
            Some(w) => (w, true),
            None => (self.audio.estimated_power_w, false),
        }
    }

    /// Fan power, and whether any fan contributes a measured value. That flag
    /// selects the accumulator the sum goes into; whether the sum may be shown
    /// as exact is [`Self::fans_all_measured`].
    pub fn effective_fans_w(&self) -> (f32, bool) {
        let any_measured = self.fans.iter().any(|f| f.smc_power_w.is_some());
        let sum = self
            .fans
            .iter()
            .map(|f| f.smc_power_w.unwrap_or(f.estimated_power_w))
            .sum();
        (sum, any_measured)
    }

    /// Whether the fan power holds no modelled share: every fan is measured,
    /// or the model of an unmeasured one is 0 W (it stands still).
    pub fn fans_all_measured(&self) -> bool {
        self.fans
            .iter()
            .all(|f| f.smc_power_w.is_some() || f.estimated_power_w == 0.0)
    }

    /// Non-fan, non-keyboard portion of the 5V system rail (`PP5V_S2`: retimers, HDMI, HID).
    pub fn rail_5v_io_w(&self) -> f32 {
        if self.smc_rails.rail_5v_w <= 0.0 {
            return 0.0;
        }
        let (fans_w, _) = self.effective_fans_w();
        let (kbd_w, _) = self.effective_keyboard_w();
        (self.smc_rails.rail_5v_w - fans_w - kbd_w).max(0.0)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FanInfo {
    pub id: u32,
    pub name: String,
    pub actual_rpm: f32,
    pub min_rpm: f32,
    pub max_rpm: f32,
    pub estimated_power_w: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smc_power_w: Option<f32>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TempSensor {
    pub key: String,
    pub category: String,
    pub value_celsius: f32,
    /// True when the value is from a previous sample (sensor read failed this cycle).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// Per-process remote network host/endpoint traffic summary.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct NetEndpoint {
    /// Resolved domain/hostname (e.g. `"cloudflare.com"`, `"github.com"`,
    /// `"apple.com:5223"`, `"localhost:11434"`) or `"ip:port"` while resolving.
    pub host: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub session_rx_bytes: u64,
    pub session_tx_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProcessPower {
    pub pid: i32,
    pub name: String,
    pub power_w: f32,
    pub energy_mj: f64,
    pub alive: bool,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    pub phys_mem_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    #[serde(skip)]
    pub start_abstime: u64,
    #[serde(skip)]
    pub session_disk_read_bytes: u64,
    #[serde(skip)]
    pub session_disk_write_bytes: u64,
    #[serde(skip)]
    pub session_net_rx_bytes: u64,
    #[serde(skip)]
    pub session_net_tx_bytes: u64,
    #[serde(skip)]
    pub disk_read_bps: f64,
    #[serde(skip)]
    pub disk_write_bps: f64,
    #[serde(skip)]
    pub net_rx_bps: f64,
    #[serde(skip)]
    pub net_tx_bps: f64,
    #[serde(skip)]
    pub session_wakeups: u64,
    #[serde(skip)]
    pub wakeups_per_sec: f64,
    #[serde(skip)]
    pub session_pkg_wakeups: u64,
    #[serde(skip)]
    pub pkg_wakeups_per_sec: f64,
    #[serde(skip)]
    pub ppid: i32,
    #[serde(skip)]
    pub group_root_pid: i32,
    #[serde(skip)]
    pub group_root_name: String,
    #[serde(skip)]
    pub context: String,
    #[serde(skip)]
    pub window_title: String,
    #[serde(skip)]
    pub gui_app_name: String,
    #[serde(skip)]
    pub window_count: u16,
    #[serde(skip)]
    pub cpu_power_w: f32,
    #[serde(skip)]
    pub cpu_energy_mj: f64,
    #[serde(skip)]
    pub pcpu_power_w: f32,
    #[serde(skip)]
    pub pcpu_energy_mj: f64,
    #[serde(skip)]
    pub ecpu_power_w: f32,
    #[serde(skip)]
    pub ecpu_energy_mj: f64,
    #[serde(skip)]
    pub gpu_power_w: f32,
    #[serde(skip)]
    pub gpu_energy_mj: f64,
    #[serde(skip)]
    pub dram_power_w: f32,
    #[serde(skip)]
    pub dram_energy_mj: f64,
    #[serde(skip)]
    pub ssd_power_w: f32,
    #[serde(skip)]
    pub ssd_energy_mj: f64,
    #[serde(skip)]
    pub mem_delta_bps: f64,
    #[serde(skip)]
    pub peak_mem_bytes: u64,
    #[serde(skip)]
    pub session_pageins: u64,
    /// CPU time the process itself used while it was tracked, in
    /// nanoseconds: since it was first seen, or since it started if it
    /// started while macpow was running.
    #[serde(skip)]
    pub session_cpu_ns: u64,
    #[serde(skip)]
    pub net_endpoints: Vec<NetEndpoint>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_states_tell_a_reading_of_zero_from_no_reading() {
        use SourceState::{Absent, Ok, Pending};

        // Nothing has been read yet.
        let mut m = Metrics::default();
        let states = m.source_states();
        assert_eq!(states, SourceStates::default());
        assert_eq!(
            (states.soc, states.sys_power_w, states.fans),
            (Pending, Pending, Pending)
        );

        // The SMC has answered: this Mac measures the system and the
        // backlight (which is off: 0 W, and a reading), has no USB sensor
        // and no fans, and is still looking for its temperature sensors.
        m.smc = SmcSensors {
            sampled: true,
            system: true,
            backlight: true,
            ..SmcSensors::default()
        };
        m.sys_power_w = 12.5;
        m.published.display = true;
        let states = m.source_states();
        assert_eq!((states.sys_power_w, states.backlight_power_w), (Ok, Ok));
        assert_eq!(
            (states.usb_power_smc_w, states.adapter_power_w),
            (Absent, Absent)
        );
        assert_eq!((states.fans, states.temperatures), (Ok, Pending));
        assert_eq!(
            (states.display, states.keyboard, states.soc),
            (Ok, Pending, Pending)
        );
        m.smc.temps_discovered = true;
        assert_eq!(m.source_states().temperatures, Ok);

        // The SoC counts as read with its first clusters, also at 0 W.
        m.soc.ecpu_clusters.push(CpuCluster::default());
        assert_eq!(m.source_states().soc, Ok);

        // No SMC and no IOReport (a virtual machine): nothing will come.
        let mut vm = Metrics::default();
        vm.smc = SmcSensors {
            sampled: true,
            temps_discovered: true,
            unavailable: true,
            ..SmcSensors::default()
        };
        vm.soc.cpu_unavailable = true;
        vm.soc.rails_unavailable = true;
        let states = vm.source_states();
        assert_eq!((states.soc, states.sys_power_w), (Absent, Absent));
        assert_eq!((states.fans, states.temperatures), (Absent, Absent));

        assert_eq!(
            serde_json::to_string(&states.soc).unwrap() + &serde_json::to_string(&Ok).unwrap(),
            "\"absent\"\"ok\""
        );
        assert!(serde_json::to_string(&vm)
            .unwrap()
            .contains("\"sources\":{\"soc\":\"pending\""));
    }
}
