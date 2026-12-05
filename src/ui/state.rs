use crate::ui::format::{app_group_name, strip_control_chars, HISTORY_LEN};
use crate::ui::temp_map::{selected_cpu_core_temps, temps_by_category};
use macpow::metrics::assign_usb_port_power;
use macpow::sma::TimeSma;
use macpow::types::*;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Instant;

/// Primary telemetry projection of the `Software` section (`Tab` / `m` key).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SoftwareMode {
    /// CPU energy & power (`W` / `Wh` + thermal watt chart).
    #[default]
    Power,
    /// Disk I/O (`read + write` rate in `B/s..MB/s`, session total, throughput chart).
    Disk,
    /// Network I/O (`rx + tx` rate in `B/s..MB/s`, session total, throughput chart).
    Network,
    /// Package idle wakeups (`wakeups/s` + session total) — explains deep-idle drain.
    Wakeups,
}

impl SoftwareMode {
    pub fn next(self) -> Self {
        match self {
            Self::Power => Self::Disk,
            Self::Disk => Self::Network,
            Self::Network => Self::Wakeups,
            Self::Wakeups => Self::Power,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Power => Self::Wakeups,
            Self::Disk => Self::Power,
            Self::Network => Self::Disk,
            Self::Wakeups => Self::Network,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Power => "power",
            Self::Disk => "disk",
            Self::Network => "net",
            Self::Wakeups => "wake",
        }
    }

    pub fn title_tag(self) -> &'static str {
        match self {
            Self::Power => "Power",
            Self::Disk => "Disk I/O",
            Self::Network => "Network",
            Self::Wakeups => "Wakeups",
        }
    }
}

/// Active sort criterion within the current [`SoftwareMode`] (`s` key).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessSlice {
    /// Instantaneous rate right now (`W`, `B/s`, or `wakeups/s`).
    Power,
    /// Cumulative session total (`Wh`, bytes, or wakeups).
    #[default]
    Cumulative,
    /// Physical memory footprint (`phys_mem_bytes` desc).
    Memory,
}

impl ProcessSlice {
    pub fn next(self) -> Self {
        match self {
            Self::Cumulative => Self::Power,
            Self::Power => Self::Memory,
            Self::Memory => Self::Cumulative,
        }
    }

    pub fn label_for(self, mode: SoftwareMode) -> &'static str {
        match (self, mode) {
            (Self::Power, SoftwareMode::Power) => "power",
            (Self::Power, _) => "rate",
            (Self::Cumulative, _) => "total",
            (Self::Memory, _) => "mem",
        }
    }
}

/// Power of the SoC rows shown inside the `SoC` subtree (excludes `display_soc`,
/// `display_ext`, and `pcie`, which are displayed under `Display` and
/// `Peripherals` in the tree so no watt is counted twice).
pub fn soc_core_watts(soc: &SocPower) -> f32 {
    (soc.total_w - soc.display_soc_w - soc.display_ext_w - soc.pcie_w).max(0.0)
}

pub fn total_usb_watts(m: &Metrics) -> (f32, bool) {
    let descriptor_sum: f32 = m
        .usb_devices
        .iter()
        .map(|d| d.power_ma.unwrap_or(0) as f32 * 5.0 / 1000.0)
        .sum();
    if m.usb_power_smc_w > 0.0 {
        (m.usb_power_smc_w, true)
    } else if m.usb_power_out_w > 0.0 {
        (m.usb_power_out_w, true)
    } else {
        (descriptor_sum, false)
    }
}

macro_rules! sma_fields {
    ($($f:ident),*) => {
        pub struct MetricsSma { $( pub $f: TimeSma, )* }
        impl MetricsSma {
            pub fn new(w: f64) -> Self { Self { $( $f: TimeSma::new(w), )* } }
            pub fn set_all_windows(&mut self, s: f64) { $( self.$f.set_window(s); )* }
            pub fn clear_all(&mut self) { $( self.$f.clear(); )* }
        }
    }
}

sma_fields!(
    soc_core,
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
    display,
    backlight,
    keyboard,
    audio,
    fan_total,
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
        self.ssd.push(m.ssd_power_w);
        self.display.push(m.display.estimated_power_w);
        self.backlight.push(if m.backlight_power_w > 0.0 {
            m.backlight_power_w
        } else {
            m.display.estimated_power_w
        });
        self.keyboard.push(m.keyboard.estimated_power_w);
        self.audio.push(m.audio.estimated_power_w);
        self.fan_total
            .push(m.fans.iter().map(|f| f.estimated_power_w).sum());
        self.wifi.push(if m.wifi_power_w > 0.0 {
            m.wifi_power_w
        } else {
            m.wifi.estimated_power_w
        });
        self.bluetooth.push(m.bluetooth_power_w);
        let (usb_w, _) = total_usb_watts(m);
        self.usb.push(usb_w);
        self.sys.push(m.sys_power_w);
        self.battery.push(m.battery.drain_w as f32);

        let disp_w = self.backlight.get() + self.display_soc.get() + self.display_ext.get();
        let periph_w = self.wifi.get() + self.bluetooth.get() + self.pcie.get() + self.usb.get();
        let subsystems_w = self.soc_core.get()
            + self.ssd.get()
            + disp_w
            + self.keyboard.get()
            + self.audio.get()
            + self.fan_total.get()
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

pub struct SessionState {
    pub started_at: Instant,
    pub baseline: CumulativeTotals,
    pub adapter_est_wh: f64,
    last_ingest_at: Option<Instant>,
    pub temp_bounds: BTreeMap<String, (f32, f32)>,
    pub history: BTreeMap<&'static str, VecDeque<f64>>,
    pub current_by_key: BTreeMap<&'static str, f64>,
    pub labels: BTreeMap<&'static str, String>,
    /// Multi-dimensional Inspector summary line for the bottom border of charts.
    pub inspector_by_key: BTreeMap<&'static str, String>,
    pub proc_keys: HashMap<i32, &'static str>,
    proc_io_keys: HashMap<(i32, u8), &'static str>,
    group_keys: HashMap<(String, u8), &'static str>,
    usb_loc_keys: HashMap<(u32, u8), &'static str>,
    proc_starts: HashMap<i32, u64>,
    pub proc_baseline: HashMap<i32, f64>,
    pub proc_total_baseline: f64,
    pub proc_disk_total_baseline: u64,
    pub proc_net_total_baseline: u64,
    pub proc_wakeups_total_baseline: u64,
    pub proc_base_disk: HashMap<i32, (u64, u64)>,
    pub proc_base_net: HashMap<i32, (u64, u64)>,
    pub proc_base_wakeups: HashMap<i32, u64>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionState {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            baseline: CumulativeTotals::default(),
            adapter_est_wh: 0.0,
            last_ingest_at: None,
            temp_bounds: BTreeMap::new(),
            history: BTreeMap::new(),
            current_by_key: BTreeMap::new(),
            labels: BTreeMap::new(),
            inspector_by_key: BTreeMap::new(),
            proc_keys: HashMap::new(),
            proc_io_keys: HashMap::new(),
            group_keys: HashMap::new(),
            usb_loc_keys: HashMap::new(),
            proc_starts: HashMap::new(),
            proc_baseline: HashMap::new(),
            proc_total_baseline: 0.0,
            proc_disk_total_baseline: 0,
            proc_net_total_baseline: 0,
            proc_wakeups_total_baseline: 0,
            proc_base_disk: HashMap::new(),
            proc_base_net: HashMap::new(),
            proc_base_wakeups: HashMap::new(),
        }
    }

    pub fn push_history(&mut self, key: &'static str, val: f64) {
        let buf = self
            .history
            .entry(key)
            .or_insert_with(|| VecDeque::with_capacity(HISTORY_LEN + 1));
        buf.push_back(val);
        if buf.len() > HISTORY_LEN {
            buf.pop_front();
        }
    }

    pub fn reset(&mut self, m: &Metrics, sma: &mut MetricsSma) {
        self.started_at = Instant::now();
        self.baseline = m.cumulative.clone();
        self.adapter_est_wh = 0.0;
        sma.clear_all();
        self.temp_bounds.clear();
        self.history.clear();
        self.current_by_key.clear();
        self.inspector_by_key.clear();

        let procs = active_process_slice_source(m);
        let synthetic = m.process_candidates.is_empty();
        self.proc_baseline = procs.iter().map(|p| (p.pid, p.energy_mj)).collect();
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
        self.proc_base_wakeups = procs.iter().map(|p| (p.pid, p.session_wakeups)).collect();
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

        let now = Instant::now();
        if let Some(prev) = self.last_ingest_at {
            let dt_h = now.duration_since(prev).as_secs_f64() / 3600.0;
            if m.adapter.connected && m.adapter_power_w <= 0.0 {
                self.adapter_est_wh += sma.adapter.get() as f64 * dt_h;
            }
        }
        self.last_ingest_at = Some(now);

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
            let key = proc_key(&mut self.proc_keys, -(ci as i32 + 1000));
            self.push_history(key, core.watts as f64);
        }
        self.push_history("pcpu", m.soc.pcpu_total_w() as f64);
        for (ci, core) in m.soc.pcpu_cluster.cores.iter().enumerate() {
            let key = proc_key(&mut self.proc_keys, -(ci as i32 + 2000));
            self.push_history(key, core.watts as f64);
        }
        self.push_history("gpu", m.soc.gpu_w as f64);
        self.push_history("ane", m.soc.ane_w as f64);
        for (ai, (_, watts)) in m.soc.ane_parts.iter().enumerate() {
            let key = proc_key(&mut self.proc_keys, -(ai as i32 + 3000));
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
        self.push_history("ssd", m.ssd_power_w as f64);

        let bl_raw = if m.backlight_power_w > 0.0 {
            m.backlight_power_w
        } else {
            m.display.estimated_power_w
        };
        let disp_raw = bl_raw + m.soc.display_soc_w + m.soc.display_ext_w;
        self.push_history("display", disp_raw as f64);
        self.push_history("backlight", bl_raw as f64);
        self.push_history("keyboard", m.keyboard.estimated_power_w as f64);
        self.push_history("audio", m.audio.estimated_power_w as f64);
        let fans_raw: f64 = m.fans.iter().map(|f| f.estimated_power_w as f64).sum();
        self.push_history("fans", fans_raw);
        for (i, fan) in m.fans.iter().enumerate() {
            self.push_history(fan_key(i), fan.estimated_power_w as f64);
        }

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

        let wifi_raw = if m.wifi_power_w > 0.0 {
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

        let periph_raw = wifi_raw + m.bluetooth_power_w + m.soc.pcie_w + usb_total_w;
        self.push_history("peripherals", periph_raw as f64);

        let subsystems_raw = soc_core_watts(&m.soc)
            + m.ssd_power_w
            + disp_raw
            + m.keyboard.estimated_power_w
            + m.audio.estimated_power_w
            + fans_raw as f32
            + periph_raw;
        let rest_raw = (m.sys_power_w - subsystems_raw).max(0.0);
        self.push_history("rest_of_sys", rest_raw as f64);

        self.push_history("system", m.sys_power_w as f64);
        self.push_history("battery", m.battery.drain_w.abs());
        self.push_history(
            "adapter",
            if m.adapter_power_w > 0.0 {
                m.adapter_power_w as f64
            } else {
                sma.adapter.get() as f64
            },
        );
        self.push_history("software", m.all_procs_power_w as f64);
        self.push_history("software_disk", m.all_procs_disk_bps);
        self.push_history("software_net", m.all_procs_net_bps);
        self.push_history("software_wk", m.all_procs_wakeups_per_sec);

        let procs = active_process_slice_source(m);
        let mut live_pids: HashSet<i32> = HashSet::with_capacity(procs.len());
        let mut group_sums: HashMap<String, (usize, f64, f64, f64, f64)> = HashMap::new();

        for p in procs {
            live_pids.insert(p.pid);
            let key = proc_key(&mut self.proc_keys, p.pid);
            let rkey = proc_io_key(&mut self.proc_io_keys, p.pid, 1);
            let wkey = proc_io_key(&mut self.proc_io_keys, p.pid, 2);
            let rxkey = proc_io_key(&mut self.proc_io_keys, p.pid, 3);
            let txkey = proc_io_key(&mut self.proc_io_keys, p.pid, 4);
            let dkey = proc_io_key(&mut self.proc_io_keys, p.pid, 5);
            let nkey = proc_io_key(&mut self.proc_io_keys, p.pid, 6);
            let wkkey = proc_io_key(&mut self.proc_io_keys, p.pid, 7);

            if p.start_abstime != 0 {
                if let Some(&prev_start) = self.proc_starts.get(&p.pid) {
                    if prev_start != 0 && prev_start != p.start_abstime {
                        self.proc_baseline.remove(&p.pid);
                        self.proc_base_disk.remove(&p.pid);
                        self.proc_base_net.remove(&p.pid);
                        self.proc_base_wakeups.remove(&p.pid);
                        for k in [key, rkey, wkey, rxkey, txkey, dkey, nkey, wkkey] {
                            self.history.remove(k);
                            self.labels.remove(k);
                            self.inspector_by_key.remove(k);
                        }
                        collapsed.insert(key);
                    }
                }
                self.proc_starts.insert(p.pid, p.start_abstime);
            }

            let disk_bps = p.disk_read_bps + p.disk_write_bps;
            let net_bps = p.net_rx_bps + p.net_tx_bps;
            self.push_history(key, p.power_w as f64);
            self.push_history(rkey, p.disk_read_bps);
            self.push_history(wkey, p.disk_write_bps);
            self.push_history(rxkey, p.net_rx_bps);
            self.push_history(txkey, p.net_tx_bps);
            self.push_history(dkey, disk_bps);
            self.push_history(nkey, net_bps);
            self.push_history(wkkey, p.wakeups_per_sec);

            self.proc_base_disk.entry(p.pid).or_insert((0, 0));
            self.proc_base_net.entry(p.pid).or_insert((0, 0));
            self.proc_base_wakeups.entry(p.pid).or_insert(0);

            let clean = strip_control_chars(&p.name);
            let gname = app_group_name(&clean).to_string();
            let entry = group_sums.entry(gname).or_insert((0, 0.0, 0.0, 0.0, 0.0));
            entry.0 += 1;
            entry.1 += p.power_w as f64;
            entry.2 += disk_bps;
            entry.3 += net_bps;
            entry.4 += p.wakeups_per_sec;
        }

        // Record group-level sparkline histories for multi-process app families.
        for (gname, (count, pwr, dsk, net_r, wk)) in group_sums {
            if count >= 2 {
                let gp = self.app_group_key(&gname, 1);
                let gd = self.app_group_key(&gname, 2);
                let gn = self.app_group_key(&gname, 3);
                let gw = self.app_group_key(&gname, 4);
                self.push_history(gp, pwr);
                self.push_history(gd, dsk);
                self.push_history(gn, net_r);
                self.push_history(gw, wk);
            }
        }

        let stale_pids: Vec<i32> = self
            .proc_base_disk
            .keys()
            .copied()
            .filter(|pid| !live_pids.contains(pid))
            .collect();
        for pid in stale_pids {
            let pkey = proc_key(&mut self.proc_keys, pid);
            let rkey = proc_io_key(&mut self.proc_io_keys, pid, 1);
            let wkey = proc_io_key(&mut self.proc_io_keys, pid, 2);
            let rxkey = proc_io_key(&mut self.proc_io_keys, pid, 3);
            let txkey = proc_io_key(&mut self.proc_io_keys, pid, 4);
            let dkey = proc_io_key(&mut self.proc_io_keys, pid, 5);
            let nkey = proc_io_key(&mut self.proc_io_keys, pid, 6);
            let wkkey = proc_io_key(&mut self.proc_io_keys, pid, 7);
            let all_k = [pkey, rkey, wkey, rxkey, txkey, dkey, nkey, wkkey];
            if !all_k.iter().any(|k| pinned.contains(k)) {
                self.proc_starts.remove(&pid);
                self.proc_baseline.remove(&pid);
                self.proc_base_disk.remove(&pid);
                self.proc_base_net.remove(&pid);
                self.proc_base_wakeups.remove(&pid);
                collapsed.remove(pkey);
                for k in all_k {
                    self.history.remove(k);
                    self.current_by_key.remove(k);
                    self.labels.remove(k);
                    self.inspector_by_key.remove(k);
                }
            }
        }

        let e_count: usize = m.soc.ecpu_clusters.iter().map(|c| c.cores.len()).sum();
        let p_count = m.soc.pcpu_cluster.cores.len();
        let (e_temps, p_temps) = selected_cpu_core_temps(&m.temperatures, e_count, p_count);
        let mut cat_now = temps_by_category(&m.temperatures);
        let cpu_vals: Vec<f32> = e_temps
            .iter()
            .chain(p_temps.iter())
            .map(|(v, _)| *v)
            .collect();
        if !cpu_vals.is_empty() {
            cat_now.insert("CPU".to_string(), cpu_vals);
        }
        for (cat, vals) in &cat_now {
            if vals.is_empty() {
                continue;
            }
            let cur_min = vals.iter().copied().fold(f32::INFINITY, f32::min);
            let cur_max = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let entry = self
                .temp_bounds
                .entry(cat.clone())
                .or_insert((cur_min, cur_max));
            entry.0 = entry.0.min(cur_min);
            entry.1 = entry.1.max(cur_max);
        }
    }

    pub fn usb_dev_key(&mut self, location_id: u32, fallback_idx: usize, kind: u8) -> &'static str {
        usb_device_key(&mut self.usb_loc_keys, location_id, fallback_idx, kind)
    }

    pub fn proc_sub_key(&mut self, pid: i32, kind: u8) -> &'static str {
        proc_io_key(&mut self.proc_io_keys, pid, kind)
    }

    pub fn app_group_key(&mut self, group_name: &str, kind: u8) -> &'static str {
        let key_tuple = (group_name.to_string(), kind);
        self.group_keys.entry(key_tuple).or_insert_with(|| {
            let prefix = match kind {
                0 => "grp.row",
                1 => "grp.pwr",
                2 => "grp.disk",
                3 => "grp.net",
                _ => "grp.wk",
            };
            Box::leak(format!("{prefix}.{group_name}").into_boxed_str())
        })
    }

    pub fn wh_diff(&self, cur: f64, base: f64) -> f64 {
        (cur - base).max(0.0)
    }

    pub fn bytes_diff(&self, cur: u64, base: u64) -> f64 {
        cur.saturating_sub(base) as f64
    }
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

pub fn bt_header_key(index: usize) -> &'static str {
    const KEYS: [&str; 16] = [
        "bt_hdr0", "bt_hdr1", "bt_hdr2", "bt_hdr3", "bt_hdr4", "bt_hdr5", "bt_hdr6", "bt_hdr7",
        "bt_hdr8", "bt_hdr9", "bt_hdr10", "bt_hdr11", "bt_hdr12", "bt_hdr13", "bt_hdr14",
        "bt_hdr15",
    ];
    KEYS.get(index).copied().unwrap_or("bt_hdr0")
}

pub fn bt_dev_key(index: usize) -> &'static str {
    const KEYS: [&str; 16] = [
        "bt_dev0", "bt_dev1", "bt_dev2", "bt_dev3", "bt_dev4", "bt_dev5", "bt_dev6", "bt_dev7",
        "bt_dev8", "bt_dev9", "bt_dev10", "bt_dev11", "bt_dev12", "bt_dev13", "bt_dev14",
        "bt_dev15",
    ];
    KEYS.get(index).copied().unwrap_or("bt_dev0")
}

pub fn proc_key(cache: &mut HashMap<i32, &'static str>, pid: i32) -> &'static str {
    cache
        .entry(pid)
        .or_insert_with(|| Box::leak(format!("pid.{pid}").into_boxed_str()))
}

fn proc_io_key(cache: &mut HashMap<(i32, u8), &'static str>, pid: i32, kind: u8) -> &'static str {
    cache.entry((pid, kind)).or_insert_with(|| {
        let tag = match kind {
            1 => "dr",
            2 => "dw",
            3 => "rx",
            4 => "tx",
            5 => "disk",
            6 => "net",
            _ => "wk",
        };
        Box::leak(format!("pio.{tag}.{pid}").into_boxed_str())
    })
}
