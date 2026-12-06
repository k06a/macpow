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
    pub vrm_input_wh: f64,
    pub vrm_psvr_wh: f64,
    pub vrm_3v8_wh: f64,
    pub vrm_ppmc_wh: f64,
    pub vrm_ppsc_wh: f64,
    pub rail_5v_io_wh: f64,
    pub wifi_smc_wh: f64,
    pub wifi_est_wh: f64,
    pub usb_smc_wh: f64,
    pub bluetooth_wh: f64,
    pub sys_wh: f64,
    /// Net signed battery energy in Wh: positive = drained from battery,
    /// negative = charged into battery.
    pub battery_net_wh: f64,
    pub battery_drained_wh: f64,
    pub battery_charged_wh: f64,
    pub adapter_smc_wh: f64,
    pub net_down_bytes: u64,
    pub net_up_bytes: u64,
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

impl Metrics {
    /// Net VRM / PMIC conversion & SoC board-rail watts outside `soc.total_w`.
    /// Returns `0.0` when `soc.total_w` has not published yet or omits gated
    /// rails (`rails_unavailable` / `cpu_unavailable`, e.g. a brand-new SoC running
    /// on PMP + AGX before CLPC hashes exist), so unmeasured DRAM/ANE/Fabric power
    /// is never misreported as VRM heat loss.
    pub fn vrm_loss_w(&self) -> f32 {
        if (self.soc.total_w <= 0.0 && self.soc.ecpu_clusters.is_empty())
            || self.soc.rails_unavailable
            || self.soc.cpu_unavailable
        {
            return 0.0;
        }
        (self.smc_rails.vrm_input_w - self.soc.total_w).max(0.0)
    }

    pub fn effective_ssd_w(&self) -> (f32, bool) {
        if self.smc_rails.ssd_rail_w > 0.0 {
            (self.smc_rails.ssd_rail_w, true)
        } else {
            (self.ssd_power_w, false)
        }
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

    pub fn effective_fans_w(&self) -> (f32, bool) {
        let any_measured = self.fans.iter().any(|f| f.smc_power_w.is_some());
        let sum = self
            .fans
            .iter()
            .map(|f| f.smc_power_w.unwrap_or(f.estimated_power_w))
            .sum();
        (sum, any_measured)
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
    #[serde(skip)]
    pub net_endpoints: Vec<NetEndpoint>,
}
