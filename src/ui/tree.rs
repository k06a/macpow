use crate::io_counters::OTHER_HOSTS_LABEL;
use crate::metrics::assign_usb_port_power;
use crate::types::*;
use crate::ui::format::*;
use crate::ui::state::*;
use crate::ui::temp_map::{selected_cpu_core_temps, temps_by_category, CategoryTemps};
use ratatui::style::{Color, Modifier, Style};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Supply,
    Hardware,
    Software(SoftwareMode),
}

pub struct ViewConfig<'a> {
    pub sw_mode: SoftwareMode,
    pub proc_slice: ProcessSlice,
    pub grouped: bool,
    pub quiet: bool,
    pub filter: &'a str,
    pub machine_name: &'a str,
    pub keep_pid: Option<i32>,
    pub keep_root_pid: Option<i32>,
}

pub struct TreeRow {
    pub pct: String,
    pub wh_for_pct: Option<(f64, f32)>,
    pub prefix: String,
    pub label: String,
    pub freq: String,
    pub temp: String,
    pub current: String,
    pub total: String,
    pub label_style: Style,
    pub current_style: Style,
    pub key: Option<&'static str>,
    pub chart_key: Option<&'static str>,
    pub parent: Option<&'static str>,
    /// Live PID when this row represents a single running process (`x` SIGTERM).
    pub pid: Option<i32>,
    /// Window-owning PID when this row (or group) owns a desktop window (`❐`, `w` focus).
    pub window_pid: Option<i32>,
    /// Causal application `root_pid` for keeping the selected app focused across mode tabs.
    pub root_pid: Option<i32>,
    pub has_children: bool,
    pub pinned: bool,
    pub is_sep: bool,
    pub section: Option<SectionKind>,
    pub power_prefix: Option<PowerPrefix>,
}

impl TreeRow {
    pub fn pw(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        style: Style,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            (watts, wh),
            style,
            PowerPrefix::Exact,
        )
    }

    pub fn pw_est(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        style: Style,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            (watts, wh),
            style,
            PowerPrefix::Estimated,
        )
    }

    pub fn pw_max(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        style: Style,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            (watts, wh),
            style,
            PowerPrefix::MaxBound,
        )
    }

    fn pw_inner(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        (watts, wh): (f32, f64),
        style: Style,
        power_prefix: PowerPrefix,
    ) -> Self {
        let w = watts + 0.0;
        let current = match power_prefix {
            PowerPrefix::Exact => format!("{:>7.3} W", w),
            PowerPrefix::Estimated => format!("≈{:.3} W", w),
            PowerPrefix::MaxBound => format!("≤{:.3} W", w),
        };
        let total = match power_prefix {
            PowerPrefix::Exact => fmt_wh(wh),
            PowerPrefix::Estimated => format!("≈{}", fmt_wh(wh).trim_start()),
            PowerPrefix::MaxBound => format!("≤{}", fmt_wh(wh).trim_start()),
        };
        Self {
            pct: String::new(),
            wh_for_pct: Some((wh.abs(), w.abs())),
            prefix: prefix.to_string(),
            label: label.to_string(),
            freq: String::new(),
            temp: String::new(),
            current,
            total,
            label_style: style.fg(style.fg.unwrap_or(power_color(w.abs()))),
            current_style: Style::default().fg(power_color(w.abs())),
            key: Some(key),
            chart_key: Some(key),
            parent,
            pid: None,
            window_pid: None,
            root_pid: None,
            has_children: false,
            pinned: false,
            is_sep: false,
            section: None,
            power_prefix: Some(power_prefix),
        }
    }

    pub fn sensors(mut self, freq: &str, temp: &str) -> Self {
        self.freq = freq.to_string();
        self.temp = temp.to_string();
        self
    }

    pub fn info(
        key: Option<&'static str>,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        current: &str,
        total: &str,
        style: Style,
    ) -> Self {
        Self {
            pct: String::new(),
            wh_for_pct: None,
            prefix: prefix.to_string(),
            label: label.to_string(),
            freq: String::new(),
            temp: String::new(),
            current: current.to_string(),
            total: total.to_string(),
            label_style: style,
            current_style: style,
            key,
            chart_key: key,
            parent,
            pid: None,
            window_pid: None,
            root_pid: None,
            has_children: false,
            pinned: false,
            is_sep: false,
            section: None,
            power_prefix: None,
        }
    }

    pub fn section(kind: SectionKind) -> Self {
        let (key, chart_key, is_sep) = match kind {
            SectionKind::Software(mode) => {
                let ck = match mode {
                    SoftwareMode::Power => "software",
                    SoftwareMode::Memory => "software_mem",
                    SoftwareMode::Disk => "software_disk",
                    SoftwareMode::Network => "software_net",
                    SoftwareMode::Wakeups => "software_wk",
                };
                (Some("sw_tabs"), Some(ck), false)
            }
            _ => (None, None, true),
        };
        Self {
            pct: String::new(),
            wh_for_pct: None,
            prefix: String::new(),
            label: String::new(),
            freq: String::new(),
            temp: String::new(),
            current: String::new(),
            total: String::new(),
            label_style: DIM,
            current_style: DIM,
            key,
            chart_key,
            parent: None,
            pid: None,
            window_pid: None,
            root_pid: None,
            has_children: false,
            pinned: false,
            is_sep,
            section: Some(kind),
            power_prefix: None,
        }
    }

    pub fn with_children(mut self, has_children: bool) -> Self {
        self.has_children = has_children;
        self
    }

    /// Turns a power row into one whose power has no source: `n/a` instead of
    /// a number, no energy, no share. A row that keeps its place and its
    /// other columns (usage, frequency, temperature) but must not show 0 W as
    /// if that had been measured.
    pub fn power_unavailable(mut self) -> Self {
        self.current = "n/a".into();
        self.total.clear();
        self.pct.clear();
        self.wh_for_pct = None;
        self.current_style = DIM;
        self.power_prefix = None;
        self
    }

    /// [`Self::power_unavailable`] if `unavailable`, else the row as it is.
    pub fn power_unavailable_if(self, unavailable: bool) -> Self {
        if unavailable {
            self.power_unavailable()
        } else {
            self
        }
    }
}

pub fn split_usage_by_tier(
    usage: &[f32],
    high_tier: &[bool],
    e_count: usize,
    p_count: usize,
) -> (Vec<f32>, Vec<f32>) {
    let consistent = high_tier.len() == usage.len()
        && high_tier.iter().filter(|h| **h).count() == p_count
        && high_tier.len() == e_count + p_count;
    if consistent {
        let pick = |want: bool| -> Vec<f32> {
            usage
                .iter()
                .zip(high_tier)
                .filter(|(_, h)| **h == want)
                .map(|(u, _)| *u)
                .collect()
        };
        (pick(false), pick(true))
    } else {
        (
            usage.iter().skip(p_count).take(e_count).copied().collect(),
            usage.iter().take(p_count).copied().collect(),
        )
    }
}

pub fn tier_label(name: Option<&str>, fallback: &str) -> String {
    let initials: Vec<String> = name
        .unwrap_or("")
        .split('+')
        .filter_map(|part| part.trim().chars().next())
        .map(|c| c.to_ascii_uppercase().to_string())
        .collect();
    if initials.is_empty() {
        format!("{fallback}-Cores")
    } else {
        format!("{}-Cores", initials.join("+"))
    }
}

/// The range of a group of temperature readings, "62–64°C", or the one value
/// they round to. `stale`: some of the readings are not from this sample
/// (their sensors could not be read and their last readings stand in); the
/// result is then marked with `~`, as a stale reading of a single core is.
fn format_temp_envelope(vals: &[f32], stale: bool) -> String {
    if vals.is_empty() {
        return String::new();
    }
    let mark = if stale { "~" } else { "" };
    let lo = vals.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if (lo.round() as i32) < (hi.round() as i32) {
        format!("{mark}{:.0}–{:.0}°C", lo, hi)
    } else {
        let avg = vals.iter().sum::<f32>() / vals.len() as f32;
        format!("{mark}{:.0}°C", avg)
    }
}

/// [`format_temp_envelope`] of the readings of `sensors`.
fn sensors_envelope<'a>(sensors: impl IntoIterator<Item = &'a TempSensor>) -> String {
    let mut values = Vec::new();
    let mut stale = false;
    for sensor in sensors {
        values.push(sensor.value_celsius);
        stale |= sensor.stale;
    }
    format_temp_envelope(&values, stale)
}

/// The reading of one sensor: "64°C", or "~64°C" when it is a stale one.
fn sensor_temp(sensor: &TempSensor) -> String {
    format_temp_envelope(&[sensor.value_celsius], sensor.stale)
}

fn is_generic_helper_context(ctx: &str) -> bool {
    matches!(
        ctx,
        "" | "GPU"
            | "Network"
            | "Audio"
            | "Camera/Video"
            | "Storage"
            | "Node Worker"
            | "Extension"
            | "Renderer"
            | "Crashpad"
            | "ext-host"
            | "fileWatcher"
            | "shared-process"
            | "mcp-process"
            | "terminal pty-host"
            | "utility"
    )
}

struct ProcMetrics<'a> {
    p: &'a ProcessPower,
    clean_name: String,
    detail_tag: String,
    root_pid: i32,
    group_name: String,
    adj_mj: f64,
    adj_pcpu_mj: f64,
    adj_ecpu_mj: f64,
    adj_gpu_mj: f64,
    adj_dram_mj: f64,
    adj_ssd_mj: f64,
    session_dr: u64,
    session_dw: u64,
    session_rx: u64,
    session_tx: u64,
    adj_endpoints: Vec<NetEndpoint>,
    session_wk: u64,
    /// Package wake-ups and page-ins since the last reset, like `session_wk`.
    session_pkg_wk: u64,
    session_pageins: u64,
    disk_bps: f64,
    net_rx_bps: f64,
    net_tx_bps: f64,
    net_bps: f64,
    no_sleep: bool,
    assert_summary: String,
}

impl ProcMetrics<'_> {
    fn mode_pair(&self, mode: SoftwareMode) -> (f64, f64) {
        match mode {
            SoftwareMode::Power => (self.p.power_w as f64, self.adj_mj),
            SoftwareMode::Memory => {
                let used = if self.p.alive {
                    self.p.phys_mem_bytes as f64
                } else {
                    0.0
                };
                (self.p.mem_delta_bps.abs(), used)
            }
            SoftwareMode::Disk => (self.disk_bps, (self.session_dr + self.session_dw) as f64),
            SoftwareMode::Network => (self.net_bps, (self.session_rx + self.session_tx) as f64),
            SoftwareMode::Wakeups => (self.p.wakeups_per_sec, self.session_wk as f64),
        }
    }

    fn inspector_line(&self) -> String {
        let mut parts = vec![
            format!("Pwr {}", fmt_adaptive_power_est(self.p.power_w).trim()),
            format!(
                "Disk {} ({})",
                human_rate(self.disk_bps).trim(),
                human_bytes((self.session_dr + self.session_dw) as f64)
            ),
            format!(
                "Net {} ({})",
                human_rate(self.net_bps).trim(),
                human_bytes((self.session_rx + self.session_tx) as f64)
            ),
            format!(
                "Wake {} ({})",
                fmt_wakeups_rate(self.p.wakeups_per_sec).trim(),
                fmt_count(self.session_wk)
            ),
        ];
        if self.p.alive && self.p.phys_mem_bytes > 0 {
            parts.insert(
                0,
                format!(
                    "Mem {} ({})",
                    human_bytes(self.p.phys_mem_bytes as f64),
                    fmt_signed_rate(self.p.mem_delta_bps)
                ),
            );
        }
        if !self.assert_summary.is_empty() {
            parts.insert(0, format!("Lock: {}", self.assert_summary));
        }
        parts.join(" · ")
    }
}

fn build_sleep_assertion_map(assertions: &[PowerAssertion]) -> HashMap<i32, Vec<String>> {
    let mut map: HashMap<i32, Vec<String>> = HashMap::new();
    for a in assertions {
        if matches!(
            a.assertion_type.as_str(),
            "PreventUserIdleSystemSleep"
                | "PreventUserIdleDisplaySleep"
                | "PreventSystemSleep"
                | "NoIdleSleepAssertion"
                | "NoDisplaySleepAssertion"
        ) {
            if let Ok(pid) = i32::try_from(a.pid) {
                let short = if a.assertion_type.contains("Display") {
                    "DisplaySleep"
                } else {
                    "SystemSleep"
                };
                let entry = map.entry(pid).or_default();
                if !entry.iter().any(|e| e == short) {
                    entry.push(short.to_string());
                }
            }
        }
    }
    map
}

pub fn build_visible_rows(
    m: &Metrics,
    s: &MetricsSma,
    session: &mut SessionState,
    collapsed: &mut HashSet<&'static str>,
    pinned: &[&'static str],
    cfg: &ViewConfig<'_>,
) -> (Vec<TreeRow>, bool) {
    let mut forced_keep_used = false;
    let is_open =
        |key: &str, collapsed: &HashSet<&'static str>| -> bool { !collapsed.contains(key) };
    // The value a chart title shows is the one its row computed in this
    // build. A key whose row is not built this time (filtered out, or shown
    // in another tab) must not keep the value of an earlier build: the chart
    // then falls back to the latest sample of the series.
    session.current_by_key.clear();

    let c = &m.cumulative;
    let b = session.baseline.clone();
    let sleep_map = build_sleep_assertion_map(&m.power_assertions);

    let e_count: usize = m.soc.ecpu_clusters.iter().map(|cl| cl.cores.len()).sum();
    let p_count = m.soc.pcpu_cluster.cores.len();
    let (e_temps, p_temps) = selected_cpu_core_temps(&m.temperatures, e_count, p_count);
    let mut temp_groups = temps_by_category(&m.temperatures);
    // The CPU row shows the per-core temperatures chosen above, not every
    // sensor of the category.
    let cpu_display_temps = CategoryTemps {
        values: e_temps.iter().chain(&p_temps).map(|(v, _)| *v).collect(),
        stale: e_temps.iter().chain(&p_temps).any(|(_, stale)| *stale),
    };
    if !cpu_display_temps.values.is_empty() {
        temp_groups.insert("CPU".to_string(), cpu_display_temps);
    }
    // No temperatures yet is "pending" only while the search for sensors is
    // still running; a Mac without an SMC will never have any.
    let temps_pending = m.temperatures.is_empty() && !m.smc.temps_discovered;
    let temp_info = |cat: &str| -> String {
        temp_groups
            .get(cat)
            .map(|temps| format_temp_envelope(&temps.values, temps.stale))
            .unwrap_or_else(|| {
                if temps_pending {
                    "pending…".into()
                } else {
                    String::new()
                }
            })
    };

    let mut rows: Vec<TreeRow> = Vec::with_capacity(96);
    let has_adapter_session =
        m.adapter.connected || session.adapter_pdo_wh.values().any(|&v| v > 1e-6);
    let has_supply = has_adapter_session || (m.battery.present && m.battery.max_capacity > 0);
    if has_supply {
        rows.push(TreeRow::section(SectionKind::Supply));
    }

    // ── Power Adapter & USB-PD Power Modes
    if has_adapter_session {
        let has_pdtr = m.adapter_measured();
        let (adapter_w, adapter_wh) = if m.adapter.connected {
            if has_pdtr {
                (
                    m.adapter_power_w,
                    session.wh_diff(c.adapter_smc_wh, b.adapter_smc_wh),
                )
            } else {
                (s.adapter.get(), session.adapter_est_wh)
            }
        } else {
            let hist_wh: f64 = session.adapter_pdo_wh.values().sum();
            (
                0.0,
                session
                    .wh_diff(c.adapter_smc_wh, b.adapter_smc_wh)
                    .max(session.adapter_est_wh)
                    .max(hist_wh),
            )
        };
        session.current_by_key.insert("adapter", adapter_w as f64);

        let active_pdo = m.adapter.active_pdo();
        let mut pdo_list: Vec<(u32, u32)> = m
            .adapter
            .pdos
            .iter()
            .map(|p| (p.voltage_mv, p.current_ma))
            .collect();
        if let Some(act) = active_pdo {
            if !pdo_list.contains(&act) {
                pdo_list.push(act);
            }
        }
        for (&pdo_k, &wh_v) in &session.adapter_pdo_wh {
            if wh_v > 1e-6 && !pdo_list.contains(&pdo_k) {
                pdo_list.push(pdo_k);
            }
        }
        pdo_list.sort_unstable();

        session.inspector_by_key.insert(
            "adapter",
            if m.adapter.connected {
                format!(
                    "Negotiated {}W ({:.2}V × {:.2}A, {} PD mode{}){}",
                    m.adapter.watts,
                    m.adapter.voltage_mv as f64 / 1000.0,
                    m.adapter.current_ma as f64 / 1000.0,
                    pdo_list.len().max(1),
                    if pdo_list.len() == 1 { "" } else { "s" },
                    if has_pdtr {
                        " · SMC PDTR rail"
                    } else {
                        " · modeled sum"
                    }
                )
            } else {
                "Disconnected (session energy retained)".into()
            },
        );
        let adapter_label = if !m.adapter.connected {
            "Power Adapter (disconnected)".to_string()
        } else if m.adapter.is_wireless {
            format!("Power Adapter {}W (wireless)", m.adapter.watts)
        } else if pdo_list.len() > 1 {
            format!(
                "Power Adapter {}W ({:.1}V × {:.2}A · {} PD modes)",
                m.adapter.watts,
                m.adapter.voltage_mv as f64 / 1000.0,
                m.adapter.current_ma as f64 / 1000.0,
                pdo_list.len()
            )
        } else {
            format!(
                "Power Adapter {}W ({:.1}V × {:.2}A)",
                m.adapter.watts,
                m.adapter.voltage_mv as f64 / 1000.0,
                m.adapter.current_ma as f64 / 1000.0
            )
        };
        let row_fn = if has_pdtr {
            TreeRow::pw
        } else {
            TreeRow::pw_est
        };
        let has_pdo_children = !pdo_list.is_empty();
        let ad_style = if m.adapter.connected {
            Style::default()
                .fg(LOW_POWER_GREEN)
                .add_modifier(Modifier::BOLD)
        } else {
            DIM
        };
        let mut r = row_fn(
            "adapter",
            None,
            "",
            &adapter_label,
            adapter_w,
            adapter_wh,
            ad_style,
        )
        .with_children(has_pdo_children);
        r.wh_for_pct = None;
        if m.adapter.connected && m.adapter.watts > 0 {
            r.pct = fmt_pct(adapter_w / m.adapter.watts as f32 * 100.0);
        }
        rows.push(r);

        if has_pdo_children && is_open("adapter", collapsed) {
            let total_pdo_wh: f64 = pdo_list
                .iter()
                .map(|k| session.adapter_pdo_wh.get(k).copied().unwrap_or(0.0))
                .sum();
            let n_pdo = pdo_list.len();
            for (pi, &(mv, ma)) in pdo_list.iter().enumerate() {
                let is_last_pdo = pi + 1 == n_pdo;
                let pfx = if is_last_pdo { "└─ " } else { "├─ " };
                let is_active = Some((mv, ma)) == active_pdo;
                let max_w = (mv as u64 * ma as u64 + 500_000) / 1_000_000;
                let pdo_w = if is_active { adapter_w } else { 0.0 };
                let pdo_wh = session
                    .adapter_pdo_wh
                    .get(&(mv, ma))
                    .copied()
                    .unwrap_or(0.0);
                let pkey = session.adapter_pdo_key(mv, ma);
                let active_tag = if is_active { " [active]" } else { "" };
                let plabel = format!(
                    "USB-PD {:>4.1}V × {:.2}A ({max_w}W max){active_tag}",
                    mv as f64 / 1000.0,
                    ma as f64 / 1000.0
                );
                session.current_by_key.insert(pkey, pdo_w as f64);
                session.labels.insert(
                    pkey,
                    format!(
                        "Adapter {:.1}V × {:.2}A ({max_w}W)",
                        mv as f64 / 1000.0,
                        ma as f64 / 1000.0
                    ),
                );
                session.inspector_by_key.insert(
                    pkey,
                    format!(
                        "PDO {:>4.1}V × {:.2}A (up to {max_w}W) · Session {}{}",
                        mv as f64 / 1000.0,
                        ma as f64 / 1000.0,
                        fmt_wh(pdo_wh).trim(),
                        if is_active {
                            " · currently negotiated"
                        } else {
                            ""
                        }
                    ),
                );
                let pstyle = if is_active {
                    Style::default()
                        .fg(LOW_POWER_GREEN)
                        .add_modifier(Modifier::BOLD)
                } else if pdo_wh > 1e-6 {
                    Style::default()
                } else {
                    DIM
                };
                let mut pr = row_fn(pkey, Some("adapter"), pfx, &plabel, pdo_w, pdo_wh, pstyle);
                pr.wh_for_pct = None;
                if !is_active {
                    pr.current_style = DIM;
                }
                pr.pct = if total_pdo_wh > 1e-6 && pdo_wh > 0.0 {
                    fmt_pct((pdo_wh / total_pdo_wh * 100.0) as f32)
                } else if total_pdo_wh <= 1e-6 && is_active && pdo_w > 0.0 {
                    "100%".into()
                } else {
                    String::new()
                };
                rows.push(pr);
            }
        }
    }

    // ── Battery
    if m.battery.present && m.battery.max_capacity > 0 {
        let batt_w = s.battery.get();
        session
            .current_by_key
            .insert("battery", batt_w.abs() as f64);
        session.inspector_by_key.insert(
            "battery",
            format!(
                "{:.2}V × {:.0}mA · {:.0}/{:.0} mAh ({:.1}% health) · {} cycles · {:.1}°C",
                m.battery.voltage_mv / 1000.0,
                m.battery.amperage_ma,
                m.battery.max_capacity_mah,
                m.battery.design_capacity_mah,
                m.battery.health_pct,
                m.battery.cycle_count,
                m.battery.temperature_c
            ),
        );
        let t = m.battery.time_remaining_min;
        let has_time = t > 0;
        // The direction of the flow decides the sign, the colour and which
        // session total is shown. Whether an adapter is attached only words
        // the status: a battery can discharge on its adapter.
        let (flow_w, flow_measured) = m.battery_flow_w();
        let on_adapter = m.battery.external_connected;
        let discharging = m.battery_discharging();
        let charged_wh = session.wh_diff(c.battery_charged_wh, b.battery_charged_wh);
        let drained_wh = session.wh_diff(c.battery_drained_wh, b.battery_drained_wh);
        let charge_status = if !on_adapter {
            if has_time {
                format!("{}h {:02}m remaining", t / 60, t % 60)
            } else {
                "estimating…".into()
            }
        } else if flow_w > 0.0 {
            "discharging on power".into()
        } else if flow_w < 0.0 && has_time {
            format!("full in {}h {:02}m", t / 60, t % 60)
        } else if flow_w < 0.0 {
            "charging…".into()
        } else {
            "on power".into()
        };
        let (display_w, display_wh, batt_style) = if discharging {
            (
                -batt_w.abs(),
                -drained_wh,
                Style::default().fg(power_color(batt_w.abs())),
            )
        } else {
            (
                batt_w.abs(),
                charged_wh,
                Style::default().fg(LOW_POWER_GREEN),
            )
        };
        let health_str = if m.battery.health_pct > 0.0 && m.battery.health_pct < 100.0 {
            format!(", health {:.0}%", m.battery.health_pct)
        } else {
            String::new()
        };
        let cycle_str = if m.battery.cycle_count > 0 {
            format!(", {} cycles", m.battery.cycle_count)
        } else {
            String::new()
        };
        let capacity_str = if m.battery.capacity_wh > 0.0 {
            format!(", {:.1} Wh", m.battery.capacity_wh)
        } else {
            String::new()
        };
        let batt_label = format!(
            "Battery ({}{}{}{})",
            charge_status, health_str, cycle_str, capacity_str,
        );
        let mut r = TreeRow::pw(
            "battery",
            None,
            "",
            &batt_label,
            display_w,
            display_wh,
            batt_style,
        )
        .sensors("", &temp_info("Battery"));
        if !flow_measured {
            // The power follows the system rail while on battery (see
            // `Metrics::battery_flow_w`); the energy stays the gauge's.
            r.current = format!("≈{:.3} W", display_w + 0.0);
            r.power_prefix = Some(PowerPrefix::Estimated);
        }
        r.wh_for_pct = None;
        r.pct = fmt_pct(m.battery.percent as f32);
        rows.push(r);
    }

    rows.push(TreeRow::section(SectionKind::Hardware));
    let hw_start = rows.len();

    // ── Precompute subsystem powers & Wh
    let soc_w = s.soc_core.get();
    let cpu_wh = session.wh_diff(c.cpu_wh, b.cpu_wh);
    let ecpu_wh = session.wh_diff(c.ecpu_wh, b.ecpu_wh);
    let pcpu_wh = session.wh_diff(c.pcpu_wh, b.pcpu_wh);
    let gpu_wh = session.wh_diff(c.gpu_wh, b.gpu_wh);
    let ane_wh = session.wh_diff(c.ane_wh, b.ane_wh);
    let dram_wh = session.wh_diff(c.dram_wh, b.dram_wh);
    let gpu_sram_wh = session.wh_diff(c.gpu_sram_wh, b.gpu_sram_wh);
    let isp_wh = session.wh_diff(c.isp_wh, b.isp_wh);
    let media_wh = session.wh_diff(c.media_wh, b.media_wh);
    let fabric_wh = session.wh_diff(c.fabric_wh, b.fabric_wh);
    let soc_wh = cpu_wh + gpu_wh + ane_wh + dram_wh + gpu_sram_wh + isp_wh + media_wh + fabric_wh;

    let (_, ssd_measured) = m.effective_ssd_w();
    let ssd_w = s.ssd.get();
    let ssd_wh = if ssd_measured {
        session.wh_diff(c.ssd_smc_wh, b.ssd_smc_wh)
    } else {
        session.wh_diff(c.ssd_wh, b.ssd_wh)
    };
    let vrm_loss_w = s.vrm_loss.get();
    let vrm_in_w = s.vrm_input.get();
    let vrm_loss_wh = session.vrm_loss_wh(m);

    let has_pdbr = m.backlight_measured();
    let bl_w = if has_pdbr {
        s.backlight.get()
    } else {
        s.display.get()
    };
    let bl_wh = if has_pdbr {
        session.wh_diff(c.backlight_wh, b.backlight_wh)
    } else {
        session.wh_diff(c.display_est_wh, b.display_est_wh)
    };
    let disp_soc_w = s.display_soc.get();
    let disp_soc_wh = session.wh_diff(c.display_soc_wh, b.display_soc_wh);
    let disp_ext_w = s.display_ext.get();
    let disp_ext_wh = session.wh_diff(c.display_ext_wh, b.display_ext_wh);
    let disp_w = bl_w + disp_soc_w + disp_ext_w;
    let disp_wh = bl_wh + disp_soc_wh + disp_ext_wh;

    let (_, kbd_measured) = m.effective_keyboard_w();
    let kbd_w = s.keyboard.get();
    let kbd_wh = if kbd_measured {
        session.wh_diff(c.keyboard_smc_wh, b.keyboard_smc_wh)
    } else {
        session.wh_diff(c.keyboard_wh, b.keyboard_wh)
    };
    let (_, audio_measured) = m.effective_audio_w();
    let audio_w = s.audio.get();
    let audio_wh = if audio_measured {
        session.wh_diff(c.audio_smc_wh, b.audio_smc_wh)
    } else {
        session.wh_diff(c.audio_wh, b.audio_wh)
    };
    // `fans_measured` (some fan has a power reading) picks the session total
    // the sum went into; `fans_exact` (no fan is modelled) picks the prefix.
    let (_, fans_measured) = m.effective_fans_w();
    let fans_exact = m.fans_all_measured();
    let fans_w = s.fan_total.get();
    let fans_wh = if fans_measured {
        session.wh_diff(c.fans_smc_wh, b.fans_smc_wh)
    } else {
        session.wh_diff(c.fans_wh, b.fans_wh)
    };
    let rail_5v_w = s.rail_5v.get();
    let rail_5v_wh = session.wh_diff(c.rail_5v_io_wh, b.rail_5v_io_wh);

    let (usb_total_w, usb_is_measured) = total_usb_watts(m);
    // Every device of the session, attached or not: a device that is
    // unplugged keeps the energy it used.
    let usb_devs_wh: f64 = c
        .usb_device_wh
        .iter()
        .map(|(location_id, &cur)| {
            let base = b.usb_device_wh.get(location_id).copied().unwrap_or(0.0);
            session.wh_diff(cur, base)
        })
        .sum();
    let usb_orphans_wh: f64 = c
        .usb_port_wh
        .iter()
        .map(|(port_idx, &cur)| {
            let base = b.usb_port_wh.get(port_idx).copied().unwrap_or(0.0);
            session.wh_diff(cur, base)
        })
        .sum();
    // What was measured (the `PUSB` rail, else the port controllers), and
    // what the USB row shows: that, or the declared maxima when nothing
    // measures the ports.
    let usb_measured_wh = if m.usb_rail_measured() {
        session.wh_diff(c.usb_smc_wh, b.usb_smc_wh)
    } else {
        session.wh_diff(c.usb_out_wh, b.usb_out_wh)
    };
    let usb_total_wh = if usb_is_measured {
        usb_measured_wh
    } else {
        usb_devs_wh + usb_orphans_wh
    };
    // Only measured USB power is part of the Connectivity total and is taken
    // out of the system total. A declared maximum is what a device may draw,
    // not what it draws: subtracting it would hide that much of "Rest of
    // System". Its own row still shows it, marked as an upper bound.
    let usb_accounted_w = accounted_usb_watts(m);

    let has_wipm = m.wifi_measured();
    let wifi_w = s.wifi.get();
    let wifi_wh = if has_wipm {
        session.wh_diff(c.wifi_smc_wh, b.wifi_smc_wh)
    } else {
        session.wh_diff(c.wifi_est_wh, b.wifi_est_wh)
    };
    let bt_w = s.bluetooth.get();
    let bt_wh = session.wh_diff(c.bluetooth_wh, b.bluetooth_wh);
    let pcie_w = s.pcie.get();
    let pcie_wh = session.wh_diff(c.pcie_wh, b.pcie_wh);

    let conn_w = wifi_w + bt_w + pcie_w + usb_accounted_w + rail_5v_w;
    let conn_wh = wifi_wh + bt_wh + pcie_wh + usb_measured_wh + rail_5v_wh;
    let human_io_w = kbd_w + audio_w + fans_w;
    let human_io_wh = kbd_wh + audio_wh + fans_wh;
    let human_io_exact = (kbd_measured || kbd_w == 0.0)
        && (audio_measured || audio_w == 0.0)
        && (fans_exact || fans_w == 0.0);
    // The 5 V row is its rail minus fans and keyboard, so it is as exact as
    // those two are; a parent is exact only if all it adds up is.
    let r5_exact = (fans_exact || fans_w == 0.0) && (kbd_measured || kbd_w == 0.0);
    let conn_exact = (has_wipm || wifi_w == 0.0) && bt_w == 0.0 && (rail_5v_w == 0.0 || r5_exact);

    let sys_w = s.sys.get();
    let sys_wh = session.wh_diff(c.sys_wh, b.sys_wh);
    let accounted_w = soc_w + vrm_loss_w + ssd_w + disp_w + human_io_w + conn_w;
    let accounted_wh = soc_wh + vrm_loss_wh + ssd_wh + disp_wh + human_io_wh + conn_wh;
    let rest_w = (sys_w - accounted_w).max(0.0);
    let rest_wh = (sys_wh - accounted_wh).max(0.0);
    let show_rest = rest_w > 0.05 && (!cfg.quiet || rest_w >= 0.05);

    let vrm_share = if vrm_in_w > 0.0 {
        vrm_loss_w / vrm_in_w
    } else {
        0.0
    };
    session.current_by_key.insert("system", sys_w as f64);
    session.current_by_key.insert("soc", soc_w as f64);
    session.current_by_key.insert("vrm", vrm_loss_w as f64);
    session
        .current_by_key
        .insert("vrm_psvr", (s.vrm_psvr.get() * vrm_share) as f64);
    session
        .current_by_key
        .insert("vrm_3v8", (s.vrm_3v8.get() * vrm_share) as f64);
    session
        .current_by_key
        .insert("vrm_ppmc", (s.vrm_ppmc.get() * vrm_share) as f64);
    session
        .current_by_key
        .insert("vrm_ppsc", (s.vrm_ppsc.get() * vrm_share) as f64);
    session.current_by_key.insert("ssd", ssd_w as f64);
    session
        .current_by_key
        .insert("ssd_b0", s.ssd_b0.get() as f64);
    session
        .current_by_key
        .insert("ssd_b1", s.ssd_b1.get() as f64);
    session.current_by_key.insert("display", disp_w as f64);
    session.current_by_key.insert("backlight", bl_w as f64);
    session
        .current_by_key
        .insert("display_soc", disp_soc_w as f64);
    session
        .current_by_key
        .insert("display_ext", disp_ext_w as f64);
    session.current_by_key.insert("human_io", human_io_w as f64);
    session.current_by_key.insert("keyboard", kbd_w as f64);
    session.current_by_key.insert("audio", audio_w as f64);
    session.current_by_key.insert("fans", fans_w as f64);
    session.current_by_key.insert("rail_5v", rail_5v_w as f64);
    session.current_by_key.insert("peripherals", conn_w as f64);
    session.current_by_key.insert("pcie", pcie_w as f64);
    session.current_by_key.insert("wifi", wifi_w as f64);
    session.current_by_key.insert("bluetooth", bt_w as f64);
    session.current_by_key.insert("usb", usb_total_w as f64);
    session.current_by_key.insert("rest_of_sys", rest_w as f64);

    if sys_w > 0.1 {
        let mut sys_parts = vec![format!("SoC {:.1}W ({:.0}%)", soc_w, soc_w / sys_w * 100.0)];
        if vrm_loss_w >= 0.1 {
            sys_parts.push(format!(
                "VRM {:.1}W ({:.0}%)",
                vrm_loss_w,
                vrm_loss_w / sys_w * 100.0
            ));
        }
        sys_parts.push(format!(
            "Disp {:.1}W ({:.0}%)",
            disp_w,
            disp_w / sys_w * 100.0
        ));
        sys_parts.push(format!(
            "Conn {:.1}W ({:.0}%)",
            conn_w,
            conn_w / sys_w * 100.0
        ));
        if !sleep_map.is_empty() {
            sys_parts.push(format!("{} sleep assertion(s)", sleep_map.len()));
        }
        if let Some(tp) = m.thermal_pressure.label() {
            sys_parts.push(tp.to_string());
        }
        session
            .inspector_by_key
            .insert("system", sys_parts.join(" · "));
    }

    // ── Root: machine name with system total (SMC PSTR)
    let mut sys_row =
        TreeRow::pw("system", None, "", cfg.machine_name, sys_w, sys_wh, BOLD).with_children(true);
    sys_row.wh_for_pct = None;
    if sys_wh > 0.0 || sys_w > 0.0 {
        sys_row.pct = "100%".into();
    }
    // Without an SMC (a virtual machine, a sandbox) nothing measures the
    // system: `n/a`, not a total of 0 W.
    rows.push(sys_row.power_unavailable_if(m.smc.unavailable));

    if is_open("system", collapsed) {
        let vrm_temps: Vec<&TempSensor> = m
            .temperatures
            .iter()
            .filter(|t| t.category == "VRM")
            .collect();
        let show_vrm =
            vrm_loss_w >= 0.02 || (!cfg.quiet && vrm_in_w > 0.0 && !vrm_temps.is_empty());
        let show_kbd = !cfg.quiet || kbd_w >= 0.01;
        let show_audio = !cfg.quiet || audio_w >= 0.01 || m.audio.playing;
        // An empty fan list after the SMC has been read is a Mac without fans
        // (or without an SMC): there is no row to show, pending or otherwise.
        let no_fans = m.fans.is_empty() && m.smc.sampled;
        let show_fans =
            !no_fans && (!cfg.quiet || fans_w >= 0.01 || m.fans.iter().any(|f| f.actual_rpm > 0.0));
        let show_rail_5v = m.smc_rails.rail_5v_w > 0.0 && (!cfg.quiet || rail_5v_w >= 0.01);
        let tp_temps: Vec<&TempSensor> = m
            .temperatures
            .iter()
            .filter(|t| t.category == "Trackpad")
            .collect();
        let show_trackpad = !cfg.quiet && !tp_temps.is_empty();
        let show_human_io = show_fans || show_audio || show_kbd || show_trackpad;
        let show_periph = !cfg.quiet
            || conn_w >= 0.01
            || m.wifi.connected
            || m.ethernet.connected
            || !m.bluetooth_devices.is_empty();

        let last_section = if show_rest {
            "rest_of_sys"
        } else if show_human_io {
            "human_io"
        } else if show_periph {
            "peripherals"
        } else {
            "ssd"
        };
        let t = |section: &str| -> &'static str {
            if section == last_section {
                "└─ "
            } else {
                "├─ "
            }
        };
        let cont_of = |section: &str| -> &'static str {
            if section == last_section {
                "   "
            } else {
                "│  "
            }
        };

        // ── SoC
        // Nothing published yet. That is "pending" only while a first sample
        // can still come: with no IOReport at all (a virtual machine, a
        // sandbox) the sampler flags both the CPU and the rails as without a
        // source, and the row says so instead of waiting for ever.
        let soc_empty = m.soc.total_w == 0.0 && m.soc.ecpu_clusters.is_empty();
        if soc_empty && m.soc.cpu_unavailable && m.soc.rails_unavailable {
            rows.push(TreeRow::info(
                Some("soc"),
                Some("system"),
                t("soc"),
                "SoC (no power source on this system)",
                "n/a",
                "",
                DIM,
            ));
        } else if soc_empty {
            rows.push(TreeRow::pw(
                "soc",
                Some("system"),
                t("soc"),
                "SoC (pending…)",
                0.0,
                0.0,
                PENDING,
            ));
        } else {
            let cp = cont_of("soc");
            let base_soc_lbl = if m.soc.cpu_unavailable {
                "SoC (GPU only)"
            } else if m.soc.rails_unavailable {
                "SoC (CPU + GPU only)"
            } else {
                "SoC"
            };
            let soc_label = base_soc_lbl.to_string();
            session.inspector_by_key.insert(
                "soc",
                format!(
                    "CPU {:.2}W · GPU {:.2}W · ANE {:.2}W · DRAM {:.2}W · Fabric {:.2}W{}",
                    s.cpu.get(),
                    s.gpu.get(),
                    s.ane.get(),
                    s.dram.get(),
                    s.fabric.get(),
                    if m.soc.energy_model_gated {
                        " · CLPC/PMP source"
                    } else {
                        ""
                    }
                ),
            );
            let soc_row = if m.soc.cpu_estimated {
                TreeRow::pw_est
            } else {
                TreeRow::pw
            };
            rows.push(
                soc_row(
                    "soc",
                    Some("system"),
                    t("soc"),
                    &soc_label,
                    soc_w,
                    soc_wh,
                    BOLD,
                )
                .with_children(true),
            );

            if is_open("soc", collapsed) {
                let cpu_usage = &m.cpu_usage_pct;
                let (e_usage, p_usage) =
                    split_usage_by_tier(cpu_usage, &m.cpu_high_tier, e_count, p_count);
                let e_tier = tier_label(m.cpu_tier_names.first().map(String::as_str), "E");
                let p_tier = tier_label(m.cpu_tier_names.get(1).map(String::as_str), "P");
                let cluster_row = if m.soc.clusters_estimated {
                    TreeRow::pw_est
                } else {
                    TreeRow::pw
                };
                let core_row = if m.soc.cores_estimated {
                    TreeRow::pw_est
                } else {
                    TreeRow::pw
                };
                let cpu_row = if m.soc.cpu_estimated {
                    TreeRow::pw_est
                } else {
                    TreeRow::pw
                };
                let e_avg_usage = if e_usage.is_empty() {
                    0.0
                } else {
                    e_usage.iter().sum::<f32>() / e_usage.len() as f32
                };
                let p_avg_usage = if p_usage.is_empty() {
                    0.0
                } else {
                    p_usage.iter().sum::<f32>() / p_usage.len() as f32
                };
                let total_cores = e_count + p_count;
                let cpu_avg_usage = if total_cores == 0 || cpu_usage.is_empty() {
                    0.0
                } else {
                    cpu_usage.iter().take(total_cores).sum::<f32>() / total_cores as f32
                };
                // No live source for CPU power: its rows keep usage, frequency
                // and temperature, and show `n/a` where 0 W would read as a
                // measurement.
                let cpu_na = m.soc.cpu_unavailable;
                let cpu_note = if cpu_na { ", power n/a" } else { "" };

                let cpu_w = s.cpu.get();
                session.current_by_key.insert("cpu", cpu_w as f64);
                session.inspector_by_key.insert(
                    "cpu",
                    format!(
                        "{e_tier}: {:.2}W ({:.0}% @ {:.0} MHz) · {p_tier}: {:.2}W ({:.0}% @ {:.0} MHz)",
                        s.ecpu.get(),
                        e_avg_usage,
                        s.ecpu_freq.get(),
                        s.pcpu.get(),
                        p_avg_usage,
                        s.pcpu_freq.get()
                    ),
                );
                rows.push(
                    cpu_row(
                        "cpu",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        &format!(
                            "CPU ({} cores, {:.0}%{})",
                            total_cores, cpu_avg_usage, cpu_note
                        ),
                        cpu_w,
                        cpu_wh,
                        Style::default(),
                    )
                    .sensors("", &temp_info("CPU"))
                    .with_children(total_cores > 0)
                    .power_unavailable_if(cpu_na),
                );

                if is_open("cpu", collapsed) {
                    let cores_envelope = |cores: &[(f32, bool)]| {
                        let vals: Vec<f32> = cores.iter().map(|(v, _)| *v).collect();
                        format_temp_envelope(&vals, cores.iter().any(|(_, stale)| *stale))
                    };
                    let e_avg_temp = cores_envelope(&e_temps);
                    let p_avg_temp = cores_envelope(&p_temps);

                    let ecpu_w = s.ecpu.get();
                    session.current_by_key.insert("ecpu", ecpu_w as f64);
                    rows.push(
                        cluster_row(
                            "ecpu",
                            Some("cpu"),
                            &format!("{cp}│  ├─ "),
                            &format!("{e_tier} ({e_count} cores, {e_avg_usage:.0}%)"),
                            ecpu_w,
                            ecpu_wh,
                            Style::default(),
                        )
                        .sensors(&fmt_freq(s.ecpu_freq.get()), &e_avg_temp)
                        .with_children(e_count > 0)
                        .power_unavailable_if(cpu_na),
                    );

                    if is_open("ecpu", collapsed) {
                        let ecpu_cont = format!("{cp}│  │  ");
                        let all_ecores: Vec<_> = m
                            .soc
                            .ecpu_clusters
                            .iter()
                            .flat_map(|cl| cl.cores.iter())
                            .collect();
                        for (ci, core) in all_ecores.iter().enumerate() {
                            let pfx = if ci + 1 == all_ecores.len() {
                                format!("{ecpu_cont}└─ ")
                            } else {
                                format!("{ecpu_cont}├─ ")
                            };
                            let key = session.proc_key_for(-(ci as i32 + 1000));
                            session.current_by_key.insert(key, core.watts as f64);
                            let temp = e_temps
                                .get(ci)
                                .map(|(t, stale)| {
                                    if *stale {
                                        format!("~{t:.0}°C")
                                    } else {
                                        format!("{t:.0}°C")
                                    }
                                })
                                .unwrap_or_default();
                            let usage = e_usage
                                .get(ci)
                                .map(|u| format!(" ({u:>3.0}%) {}", usage_bar(*u)))
                                .unwrap_or_default();
                            let core_wh = session.wh_diff(
                                c.ecpu_cores_wh.get(ci).copied().unwrap_or(0.0),
                                b.ecpu_cores_wh.get(ci).copied().unwrap_or(0.0),
                            );
                            let mut row = core_row(
                                key,
                                Some("ecpu"),
                                &pfx,
                                &format!("{:<10}{usage}", strip_control_chars(&core.name)),
                                core.watts,
                                core_wh,
                                Style::default(),
                            )
                            .sensors("", &temp);
                            if m.soc.cores_estimated {
                                row.total.clear();
                            }
                            rows.push(row.power_unavailable_if(cpu_na));
                        }
                    }

                    let pcpu_w = s.pcpu.get();
                    session.current_by_key.insert("pcpu", pcpu_w as f64);
                    rows.push(
                        cluster_row(
                            "pcpu",
                            Some("cpu"),
                            &format!("{cp}│  └─ "),
                            &format!("{p_tier} ({p_count} cores, {p_avg_usage:.0}%)"),
                            pcpu_w,
                            pcpu_wh,
                            Style::default(),
                        )
                        .sensors(&fmt_freq(s.pcpu_freq.get()), &p_avg_temp)
                        .with_children(p_count > 0)
                        .power_unavailable_if(cpu_na),
                    );

                    if is_open("pcpu", collapsed) {
                        let pcpu_cont = format!("{cp}│     ");
                        for (ci, core) in m.soc.pcpu_cluster.cores.iter().enumerate() {
                            let pfx = if ci + 1 == m.soc.pcpu_cluster.cores.len() {
                                format!("{pcpu_cont}└─ ")
                            } else {
                                format!("{pcpu_cont}├─ ")
                            };
                            let key = session.proc_key_for(-(ci as i32 + 2000));
                            session.current_by_key.insert(key, core.watts as f64);
                            let temp = p_temps
                                .get(ci)
                                .map(|(t, stale)| {
                                    if *stale {
                                        format!("~{t:.0}°C")
                                    } else {
                                        format!("{t:.0}°C")
                                    }
                                })
                                .unwrap_or_default();
                            let usage = p_usage
                                .get(ci)
                                .map(|u| format!(" ({u:>3.0}%) {}", usage_bar(*u)))
                                .unwrap_or_default();
                            let core_wh = session.wh_diff(
                                c.pcpu_cores_wh.get(ci).copied().unwrap_or(0.0),
                                b.pcpu_cores_wh.get(ci).copied().unwrap_or(0.0),
                            );
                            let mut row = core_row(
                                key,
                                Some("pcpu"),
                                &pfx,
                                &format!("{:<10}{usage}", strip_control_chars(&core.name)),
                                core.watts,
                                core_wh,
                                Style::default(),
                            )
                            .sensors("", &temp);
                            if m.soc.cores_estimated {
                                row.total.clear();
                            }
                            rows.push(row.power_unavailable_if(cpu_na));
                        }
                    }
                }

                let gpu_util = m.soc.gpu_util_device;
                let gpu_label = if m.gpu_cores > 0 {
                    format!("GPU ({} cores, {gpu_util}%)", m.gpu_cores)
                } else {
                    format!("GPU ({gpu_util}%)")
                };
                let gpu_w = s.gpu.get();
                session.current_by_key.insert("gpu", gpu_w as f64);
                session.inspector_by_key.insert(
                    "gpu",
                    format!(
                        "Device {}% · Renderer {}% · Tiler {}% · {:.0} MHz",
                        gpu_util,
                        m.soc.gpu_util_renderer,
                        m.soc.gpu_util_tiler,
                        s.gpu_freq.get()
                    ),
                );
                rows.push(
                    TreeRow::pw(
                        "gpu",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        &gpu_label,
                        gpu_w,
                        gpu_wh,
                        Style::default(),
                    )
                    .sensors(&fmt_freq(s.gpu_freq.get()), &temp_info("GPU"))
                    .with_children(true),
                );
                if is_open("gpu", collapsed) {
                    let gpu_cont = format!("{cp}│  ");
                    let gpu_color = power_color(gpu_w.abs());
                    let cores_label = if m.gpu_cores > 0 {
                        format!(
                            "{} Cores ({gpu_util:>3}%) {}",
                            m.gpu_cores,
                            usage_bar(gpu_util as f32)
                        )
                    } else {
                        format!("Cores    ({gpu_util:>3}%) {}", usage_bar(gpu_util as f32))
                    };
                    rows.push(TreeRow::info(
                        Some("gpu_cores"),
                        Some("gpu"),
                        &format!("{gpu_cont}├─ "),
                        &cores_label,
                        "",
                        "",
                        Style::default().fg(gpu_color),
                    ));
                    rows.push(TreeRow::info(
                        Some("gpu_renderer"),
                        Some("gpu"),
                        &format!("{gpu_cont}├─ "),
                        &format!(
                            "Renderer ({:>3}%) {}",
                            m.soc.gpu_util_renderer,
                            usage_bar(m.soc.gpu_util_renderer as f32)
                        ),
                        "",
                        "",
                        Style::default().fg(gpu_color),
                    ));
                    rows.push(TreeRow::info(
                        Some("gpu_tiler"),
                        Some("gpu"),
                        &format!("{gpu_cont}└─ "),
                        &format!(
                            "Tiler    ({:>3}%) {}",
                            m.soc.gpu_util_tiler,
                            usage_bar(m.soc.gpu_util_tiler as f32)
                        ),
                        "",
                        "",
                        Style::default().fg(gpu_color),
                    ));
                }

                let no_rails = m.soc.rails_unavailable;
                let unavailable =
                    |key: &'static str, prefix: &str, label: &str, temp: String| -> TreeRow {
                        let mut r =
                            TreeRow::info(Some(key), Some("soc"), prefix, label, "n/a", "", DIM);
                        r.temp = temp;
                        r
                    };

                if no_rails {
                    rows.push(unavailable(
                        "ane",
                        &format!("{cp}├─ "),
                        "ANE",
                        temp_info("ANE"),
                    ));
                } else if !cfg.quiet || s.ane.get() >= 0.005 {
                    let ane_w = s.ane.get();
                    session.current_by_key.insert("ane", ane_w as f64);
                    let ane_has_parts = m.soc.ane_parts.len() > 1;
                    rows.push(
                        TreeRow::pw(
                            "ane",
                            Some("soc"),
                            &format!("{cp}├─ "),
                            "ANE",
                            ane_w,
                            ane_wh,
                            Style::default(),
                        )
                        .sensors("", &temp_info("ANE"))
                        .with_children(ane_has_parts),
                    );
                    if ane_has_parts && is_open("ane", collapsed) {
                        let ane_cont = format!("{cp}│  ");
                        for (ai, (name, watts)) in m.soc.ane_parts.iter().enumerate() {
                            let pfx = if ai + 1 == m.soc.ane_parts.len() {
                                format!("{ane_cont}└─ ")
                            } else {
                                format!("{ane_cont}├─ ")
                            };
                            let key = session.proc_key_for(-(ai as i32 + 3000));
                            session.current_by_key.insert(key, *watts as f64);
                            let part_wh = session.wh_diff(
                                c.ane_parts_wh.get(ai).copied().unwrap_or(0.0),
                                b.ane_parts_wh.get(ai).copied().unwrap_or(0.0),
                            );
                            rows.push(TreeRow::pw(
                                key,
                                Some("ane"),
                                &pfx,
                                &strip_control_chars(name),
                                *watts,
                                part_wh,
                                Style::default(),
                            ));
                        }
                    }
                }

                let swap_note = if m.swap_in_bps + m.swap_out_bps >= 1024.0 {
                    format!(
                        ", swap {}",
                        human_rate(m.swap_in_bps + m.swap_out_bps).trim()
                    )
                } else if m.mem_pressure != MemPressure::Normal {
                    format!(", pressure: {}", m.mem_pressure.label())
                } else {
                    String::new()
                };
                let dram_name = if m.dram_gb > 0 && m.mem_used_gb > 0.0 {
                    format!("DRAM ({:.1}/{} GB{})", m.mem_used_gb, m.dram_gb, swap_note)
                } else if m.dram_gb > 0 {
                    format!("DRAM ({} GB{})", m.dram_gb, swap_note)
                } else {
                    format!("DRAM{swap_note}")
                };
                session.inspector_by_key.insert(
                    "dram",
                    format!(
                        "Used {:.1}/{} GB · Pressure: {} · Swap in {} / out {}",
                        m.mem_used_gb,
                        m.dram_gb,
                        m.mem_pressure.label(),
                        human_rate(m.swap_in_bps).trim(),
                        human_rate(m.swap_out_bps).trim()
                    ),
                );
                if no_rails {
                    rows.push(unavailable(
                        "dram",
                        &format!("{cp}├─ "),
                        &dram_name,
                        temp_info("Memory"),
                    ));
                    rows.push(unavailable(
                        "fabric",
                        &format!("{cp}└─ "),
                        "GPU SRAM, Media, ISP, Fabric",
                        String::new(),
                    ));
                } else {
                    let dram_w = s.dram.get();
                    session.current_by_key.insert("dram", dram_w as f64);
                    rows.push(
                        TreeRow::pw(
                            "dram",
                            Some("soc"),
                            &format!("{cp}├─ "),
                            &dram_name,
                            dram_w,
                            dram_wh,
                            Style::default(),
                        )
                        .sensors("", &temp_info("Memory")),
                    );
                }

                if !no_rails && !m.soc.rails_merged {
                    let gs_w = s.gpu_sram.get();
                    let med_w = s.media.get();
                    let isp_w = s.isp.get();
                    session.current_by_key.insert("gpu_sram", gs_w as f64);
                    session.current_by_key.insert("media", med_w as f64);
                    session.current_by_key.insert("isp", isp_w as f64);
                    if !cfg.quiet || gs_w >= 0.005 {
                        rows.push(TreeRow::pw(
                            "gpu_sram",
                            Some("soc"),
                            &format!("{cp}├─ "),
                            "GPU SRAM (SLC)",
                            gs_w,
                            gpu_sram_wh,
                            Style::default(),
                        ));
                    }
                    if !cfg.quiet || med_w >= 0.005 {
                        rows.push(TreeRow::pw(
                            "media",
                            Some("soc"),
                            &format!("{cp}├─ "),
                            "Media Engine",
                            med_w,
                            media_wh,
                            Style::default(),
                        ));
                    }
                    if !cfg.quiet || isp_w >= 0.005 {
                        rows.push(TreeRow::pw(
                            "isp",
                            Some("soc"),
                            &format!("{cp}├─ "),
                            "Camera (ISP)",
                            isp_w,
                            isp_wh,
                            Style::default(),
                        ));
                    }
                }

                if !no_rails {
                    let fab_w = s.fabric.get();
                    session.current_by_key.insert("fabric", fab_w as f64);
                    rows.push(soc_row(
                        "fabric",
                        Some("soc"),
                        &format!("{cp}└─ "),
                        if m.soc.rails_merged {
                            "Fabric + other SoC"
                        } else {
                            "Fabric"
                        },
                        fab_w,
                        fabric_wh,
                        Style::default(),
                    ));
                }
            }
        }

        // ── Power Regulators (VRM / PMIC conversion & SoC board rails)
        if show_vrm {
            let vrm_temp_str = sensors_envelope(vrm_temps.iter().copied());
            // Loss and efficiency compare the regulators' input with the SoC
            // total. While that total lacks rails (no source for ANE, DRAM
            // or fabric, or for the CPU) the difference is not a loss, and
            // neither figure is shown.
            let vrm_known = m.vrm_loss_known();
            let eff_pct = if vrm_known && vrm_in_w > 0.1 {
                ((m.soc.total_w / vrm_in_w).clamp(0.0, 1.0) * 100.0).round() as u32
            } else {
                0
            };
            let vrm_label = if eff_pct > 0 {
                format!("VRM / PMIC ({eff_pct}% eff)")
            } else if vrm_known {
                "VRM / PMIC".to_string()
            } else {
                "VRM / PMIC (loss n/a)".to_string()
            };
            let vrm_inputs = format!(
                "In {:.2}W (PSVR {:.2}W + 3.8V {:.2}W + PPSC {:.2}W + PPMC {:.2}W)",
                vrm_in_w,
                s.vrm_psvr.get(),
                s.vrm_3v8.get(),
                s.vrm_ppsc.get(),
                s.vrm_ppmc.get(),
            );
            session.inspector_by_key.insert(
                "vrm",
                if vrm_known {
                    format!(
                        "{vrm_inputs} − SoC {:.2}W = {:.2}W loss",
                        m.soc.total_w, vrm_loss_w
                    )
                } else {
                    format!("{vrm_inputs} · loss n/a: not every SoC rail is measured")
                },
            );

            let psvr_w = s.vrm_psvr.get();
            let r3v8_w = s.vrm_3v8.get();
            let ppmc_w = s.vrm_ppmc.get();
            let ppsc_w = s.vrm_ppsc.get();
            let has_vrm_children = psvr_w > 0.0 || r3v8_w > 0.0 || ppmc_w > 0.0 || ppsc_w > 0.0;

            rows.push(
                TreeRow::pw(
                    "vrm",
                    Some("system"),
                    t("vrm"),
                    &vrm_label,
                    vrm_loss_w,
                    vrm_loss_wh,
                    BOLD,
                )
                .sensors("", &vrm_temp_str)
                .with_children(has_vrm_children)
                .power_unavailable_if(!vrm_known),
            );

            if has_vrm_children && is_open("vrm", collapsed) {
                let vc = cont_of("vrm");
                let vrm_sensor = |key: &str| vrm_temps.iter().copied().find(|t| t.key == key);
                let temp_of =
                    |sensor: Option<&TempSensor>| sensor.map(sensor_temp).unwrap_or_default();
                let tmvr_t = temp_of(vrm_sensor("TMVR").or_else(|| vrm_sensor("TVMR")));
                let tpmp_t = temp_of(vrm_sensor("TPMP"));
                let tpsp_t = temp_of(vrm_sensor("TPSP"));
                let tvmr_t = temp_of(vrm_sensor("TVMR"));

                let mut sub: Vec<(&'static str, String, f32, f32, f64, String)> = Vec::new();
                if psvr_w > 0.0 {
                    sub.push((
                        "vrm_psvr",
                        format!("SoC Buck VRM (PSVR · {psvr_w:.1}W in)"),
                        psvr_w,
                        psvr_w * vrm_share,
                        session.vrm_stage_loss_wh(m, |c| c.vrm_psvr_wh),
                        tvmr_t,
                    ));
                }
                if r3v8_w > 0.0 {
                    sub.push((
                        "vrm_3v8",
                        if m.smc_rails.pmic_behind_3v8 {
                            format!("3.8V Feeder, other loads ({r3v8_w:.1}W in)")
                        } else {
                            format!("3.8V Feeder ({r3v8_w:.1}W in)")
                        },
                        r3v8_w,
                        r3v8_w * vrm_share,
                        session.vrm_stage_loss_wh(m, |c| c.vrm_3v8_wh),
                        tmvr_t,
                    ));
                }
                if ppmc_w > 0.0 {
                    sub.push((
                        "vrm_ppmc",
                        if m.smc_rails.pmic_behind_3v8 {
                            format!("Primary PMIC (PPMR · {ppmc_w:.1}W in)")
                        } else {
                            format!("Primary PMIC (PPMC · {ppmc_w:.1}W in)")
                        },
                        ppmc_w,
                        ppmc_w * vrm_share,
                        session.vrm_stage_loss_wh(m, |c| c.vrm_ppmc_wh),
                        tpmp_t,
                    ));
                }
                if ppsc_w > 0.0 {
                    sub.push((
                        "vrm_ppsc",
                        format!("Secondary PMIC (PPSC · {ppsc_w:.1}W in)"),
                        ppsc_w,
                        ppsc_w * vrm_share,
                        session.vrm_stage_loss_wh(m, |c| c.vrm_ppsc_wh),
                        tpsp_t,
                    ));
                }
                let sub_len = sub.len();
                for (si, (skey, slabel, in_w, loss_w, swh, stemp)) in sub.into_iter().enumerate() {
                    let pfx = if si + 1 == sub_len {
                        format!("{vc}└─ ")
                    } else {
                        format!("{vc}├─ ")
                    };
                    session.inspector_by_key.insert(
                        skey,
                        if vrm_known {
                            format!(
                                "SMC input rail {:.2}W · Stage conversion loss ≈{:.2}W ({:.0}% eff)",
                                in_w, loss_w, eff_pct
                            )
                        } else {
                            format!("SMC input rail {in_w:.2}W · loss n/a")
                        },
                    );
                    // A stage has no loss sensor: its loss is its share of
                    // the input applied to the measured total, an estimate.
                    rows.push(
                        TreeRow::pw_est(
                            skey,
                            Some("vrm"),
                            &pfx,
                            &slabel,
                            loss_w,
                            swh,
                            Style::default(),
                        )
                        .sensors("", &stemp)
                        .power_unavailable_if(!vrm_known),
                    );
                }
            }
        }

        // ── Display
        {
            let size_str = if m.display.diagonal_inches > 0.0 {
                let mut parts: Vec<String> = vec![format!("{:.0}\"", m.display.diagonal_inches)];
                if !m.display.preset_name.is_empty() {
                    parts.push(strip_control_chars(short_preset_name(
                        &m.display.preset_name,
                    )));
                } else {
                    let class = match m.display.panel_class {
                        PanelClass::Sdr => "SDR",
                        PanelClass::Hdr => "HDR",
                        PanelClass::Xdr => "XDR",
                    };
                    parts.push(class.into());
                }
                let peak = if m.display.peak_nits > 0.0 {
                    m.display.peak_nits
                } else {
                    m.display.max_nits
                };
                if m.display.nits > 0.0 && peak > 0.0 {
                    parts.push(format!("{:.0}/{:.0} nits", m.display.nits, peak));
                }
                if let Some(panel) = m.display.panel_nits {
                    parts.push(format!("panel {:.0}", panel));
                }
                if m.display.refresh_hz > 0.0 {
                    parts.push(format!("{:.0}Hz", m.display.refresh_hz));
                }
                if m.display.hdr_active {
                    parts.push(format!("HDR x{:.1}", m.display.dpb_factor));
                }
                if m.display.mie_factor > 0.01 && m.display.mie_factor < 0.98 {
                    parts.push(format!("MIE {:.0}%", m.display.mie_factor * 100.0));
                }
                format!(" {}", parts.join(" · "))
            } else {
                String::new()
            };
            let base_disp_name = if m.display.available {
                format!(
                    "Display{} ({:.0}% brightness)",
                    size_str, m.display.brightness_pct
                )
            } else {
                "Display (off)".into()
            };
            let name = base_disp_name;
            if m.display.available {
                session.inspector_by_key.insert(
                    "display",
                    format!(
                        "{}×{} · SDR {:.0} / HDR {:.0} nits (EDR {:.1}x){}{}",
                        m.display.width_px,
                        m.display.height_px,
                        m.display.preset_max_sdr_nits.max(0.0),
                        m.display.peak_nits,
                        m.display.preset_max_edr_headroom.max(1.0),
                        if m.display.supports_promotion {
                            " · ProMotion"
                        } else {
                            ""
                        },
                        if m.display.mie_factor > 0.01 {
                            format!(" · MIE {:.2}", m.display.mie_factor)
                        } else {
                            String::new()
                        }
                    ),
                );
            }
            let style = if m.display.available { BOLD } else { DIM };
            let dc = cont_of("display");
            let disp_temp = temp_info("Display");
            let has_disp_soc = disp_soc_w > 0.0005 || disp_soc_wh > 0.0;
            let has_ext = disp_ext_w > 0.0 || disp_ext_wh > 0.0;
            let disp_has_children = has_pdbr || has_disp_soc || has_ext;

            let disp_fn = if has_pdbr {
                TreeRow::pw
            } else {
                TreeRow::pw_est
            };
            let mut r = disp_fn(
                "display",
                Some("system"),
                t("display"),
                &name,
                disp_w,
                disp_wh,
                style,
            )
            .with_children(disp_has_children);
            r.temp = disp_temp;
            rows.push(r);

            if disp_has_children && is_open("display", collapsed) {
                let bl_fn = if has_pdbr {
                    TreeRow::pw
                } else {
                    TreeRow::pw_est
                };
                let bl_last = if has_disp_soc || has_ext {
                    "├─ "
                } else {
                    "└─ "
                };
                rows.push(bl_fn(
                    "backlight",
                    Some("display"),
                    &format!("{dc}{bl_last}"),
                    "Backlight",
                    bl_w,
                    bl_wh,
                    Style::default(),
                ));
                if has_disp_soc {
                    let soc_last = if has_ext { "├─ " } else { "└─ " };
                    rows.push(TreeRow::pw(
                        "display_soc",
                        Some("display"),
                        &format!("{dc}{soc_last}"),
                        "Display Engine (SoC)",
                        disp_soc_w,
                        disp_soc_wh,
                        Style::default(),
                    ));
                }
                if has_ext {
                    rows.push(TreeRow::pw(
                        "display_ext",
                        Some("display"),
                        &format!("{dc}└─ "),
                        "External Display",
                        disp_ext_w,
                        disp_ext_wh,
                        Style::default(),
                    ));
                }
            }
        }

        // ── SSD
        let raw_ssd_temps: Vec<&TempSensor> = m
            .temperatures
            .iter()
            .filter(|t| t.category == "SSD")
            .collect();
        let has_dedicated_ssd_temps = raw_ssd_temps
            .iter()
            .any(|t| t.key.starts_with("TH") || t.key.starts_with("TN"));
        let ssd_temps: Vec<&TempSensor> = if has_dedicated_ssd_temps {
            raw_ssd_temps
                .into_iter()
                .filter(|t| t.key.starts_with("TH") || t.key.starts_with("TN"))
                .collect()
        } else {
            raw_ssd_temps
        };
        let ctrl_temps: Vec<&TempSensor> = ssd_temps
            .iter()
            .copied()
            .filter(|t| t.key.starts_with("TH") || t.key.ends_with('P'))
            .collect();
        let nand_temps: Vec<&TempSensor> = ssd_temps
            .iter()
            .copied()
            .filter(|t| {
                t.key.starts_with("TN") || (!t.key.starts_with("TH") && !t.key.ends_with('P'))
            })
            .collect();
        let ssd_temp_str = if !ssd_temps.is_empty() {
            sensors_envelope(ssd_temps.iter().copied())
        } else {
            temp_info("SSD")
        };
        let ssd_label = if m.ssd_model.is_empty() {
            "Storage (SSD)".to_string()
        } else {
            format!("Storage (SSD · {})", strip_control_chars(&m.ssd_model))
        };
        session.inspector_by_key.insert(
            "ssd",
            format!(
                "{}Read {} ({}) · Write {} ({})",
                if ssd_measured {
                    format!(
                        "SMC {:.2}W (B0 {:.2}W + B1 {:.2}W) · ",
                        ssd_w,
                        s.ssd_b0.get(),
                        s.ssd_b1.get()
                    )
                } else {
                    String::new()
                },
                human_rate(m.disk.read_bytes_per_sec).trim(),
                human_bytes(session.bytes_diff(c.disk_read_bytes, b.disk_read_bytes)),
                human_rate(m.disk.write_bytes_per_sec).trim(),
                human_bytes(session.bytes_diff(c.disk_write_bytes, b.disk_write_bytes))
            ),
        );
        let ssd_row_fn = if ssd_measured {
            TreeRow::pw
        } else {
            TreeRow::pw_est
        };
        rows.push(
            ssd_row_fn(
                "ssd",
                Some("system"),
                t("ssd"),
                &ssd_label,
                ssd_w,
                ssd_wh,
                BOLD,
            )
            .sensors("", &ssd_temp_str)
            .with_children(true),
        );
        if is_open("ssd", collapsed) {
            let sc = cont_of("ssd");
            let b0_w = s.ssd_b0.get();
            let b1_w = s.ssd_b1.get();
            if ssd_measured && (b0_w > 0.0 || b1_w > 0.0) {
                let bank_temps = |prefix: &str| {
                    sensors_envelope(
                        ssd_temps
                            .iter()
                            .copied()
                            .filter(|t| t.key.starts_with(prefix)),
                    )
                };
                if b0_w > 0.0 {
                    rows.push(
                        TreeRow::pw(
                            "ssd_b0",
                            Some("ssd"),
                            &format!("{sc}├─ "),
                            "SSD Bank 0 (PHCR+PH0R)",
                            b0_w,
                            session.wh_diff(c.ssd_bank0_wh, b.ssd_bank0_wh),
                            Style::default(),
                        )
                        .sensors("", &bank_temps("TH0")),
                    );
                }
                if b1_w > 0.0 {
                    rows.push(
                        TreeRow::pw(
                            "ssd_b1",
                            Some("ssd"),
                            &format!("{sc}├─ "),
                            "SSD Bank 1 (PHDR+PH1R)",
                            b1_w,
                            session.wh_diff(c.ssd_bank1_wh, b.ssd_bank1_wh),
                            Style::default(),
                        )
                        .sensors("", &bank_temps("TH1")),
                    );
                }
            } else if !ctrl_temps.is_empty() {
                let mut r = TreeRow::info(
                    Some("ssd_ctrl"),
                    Some("ssd"),
                    &format!("{sc}├─ "),
                    "Controller",
                    "",
                    "",
                    Style::default().fg(LOW_POWER_GREEN),
                );
                r.temp = sensors_envelope(ctrl_temps.iter().copied());
                rows.push(r);
            }
            session
                .current_by_key
                .insert("disk_read", m.disk.read_bytes_per_sec);
            session
                .current_by_key
                .insert("disk_write", m.disk.write_bytes_per_sec);
            let mut rr = TreeRow::info(
                Some("disk_read"),
                Some("ssd"),
                &format!("{sc}├─ "),
                "Disk Read",
                &human_rate(m.disk.read_bytes_per_sec),
                &human_bytes(session.bytes_diff(c.disk_read_bytes, b.disk_read_bytes)),
                DATA_STYLE,
            );
            rr.temp = sensors_envelope(nand_temps.iter().copied());
            rows.push(rr);

            let wr = TreeRow::info(
                Some("disk_write"),
                Some("ssd"),
                &format!("{sc}└─ "),
                "Disk Write",
                &human_rate(m.disk.write_bytes_per_sec),
                &human_bytes(session.bytes_diff(c.disk_write_bytes, b.disk_write_bytes)),
                DATA_STYLE,
            );
            rows.push(wr);
        }

        // ── Connectivity & Ports (Ethernet, Wi-Fi, Bluetooth + batteries, USB, 5V Rail, PCIe)
        if show_periph {
            session.inspector_by_key.insert(
                "peripherals",
                format!(
                    "WiFi {:.2}W · BT {:.2}W · USB {:.2}W · 5V Rail {:.2}W · PCIe {:.2}W",
                    wifi_w, bt_w, usb_total_w, rail_5v_w, pcie_w
                ),
            );
            let conn_fn = if conn_exact {
                TreeRow::pw
            } else {
                TreeRow::pw_est
            };
            rows.push(
                conn_fn(
                    "peripherals",
                    Some("system"),
                    t("peripherals"),
                    "Connectivity & Ports",
                    conn_w,
                    conn_wh,
                    BOLD,
                )
                .with_children(true),
            );

            if is_open("peripherals", collapsed) {
                let pc = cont_of("peripherals");
                let (pp, orphan_ports) =
                    assign_usb_port_power(&m.usb_power_per_port, &m.usb_devices);
                let usb_active =
                    !m.usb_devices.is_empty() || usb_total_w > 0.0 || !orphan_ports.is_empty();
                let show_usb = !cfg.quiet || usb_active;
                let show_bt = !cfg.quiet || !m.bluetooth_devices.is_empty() || bt_w >= 0.01;
                let show_pcie = !cfg.quiet || pcie_w >= 0.005;
                let any_after_wifi = show_bt || show_usb || show_rail_5v || show_pcie;
                let any_after_bt = show_usb || show_rail_5v || show_pcie;
                let any_after_usb = show_rail_5v || show_pcie;

                // Ethernet
                if m.ethernet.connected {
                    let clean_eth_iface = strip_control_chars(&m.ethernet.interface_name);
                    let eth_iface = if clean_eth_iface.is_empty() {
                        String::new()
                    } else {
                        format!("{clean_eth_iface}, ")
                    };
                    let eth_label = if m.ethernet.link_speed_mbps > 0 {
                        format!(
                            "Ethernet ({}{})",
                            eth_iface,
                            fmt_link_speed(m.ethernet.link_speed_mbps)
                        )
                    } else if !clean_eth_iface.is_empty() {
                        format!("Ethernet ({clean_eth_iface})")
                    } else {
                        "Ethernet".into()
                    };
                    rows.push(
                        TreeRow::info(
                            Some("ethernet"),
                            Some("peripherals"),
                            &format!("{pc}├─ "),
                            &eth_label,
                            "",
                            "",
                            Style::default().fg(LOW_POWER_GREEN),
                        )
                        .with_children(true),
                    );
                    if is_open("ethernet", collapsed) {
                        let down_bps = s.eth_down.get() as f64;
                        let up_bps = s.eth_up.get() as f64;
                        session.current_by_key.insert("eth_down", down_bps);
                        session.current_by_key.insert("eth_up", up_bps);
                        let r = TreeRow::info(
                            Some("eth_down"),
                            Some("ethernet"),
                            &format!("{pc}│  ├─ "),
                            "↓ Download",
                            &human_rate(down_bps),
                            &human_bytes(session.bytes_diff(c.eth_down_bytes, b.eth_down_bytes)),
                            DATA_STYLE,
                        );
                        rows.push(r);

                        let r = TreeRow::info(
                            Some("eth_up"),
                            Some("ethernet"),
                            &format!("{pc}│  └─ "),
                            "↑ Upload",
                            &human_rate(up_bps),
                            &human_bytes(session.bytes_diff(c.eth_up_bytes, b.eth_up_bytes)),
                            DATA_STYLE,
                        );
                        rows.push(r);
                    }
                }

                // WiFi
                let clean_wifi_iface = strip_control_chars(&m.wifi.interface_name);
                let wifi_iface = if clean_wifi_iface.is_empty() {
                    String::new()
                } else {
                    format!("{clean_wifi_iface}, ")
                };
                let (wifi_name, wifi_style) = match (m.wifi.connected, m.wifi.phy_mode.is_empty()) {
                    (true, _) => {
                        let ch = if m.wifi.channel.is_empty() {
                            String::new()
                        } else {
                            format!(", ch{}", strip_control_chars(&m.wifi.channel))
                        };
                        let snr = m.wifi.rssi_dbm - m.wifi.noise_dbm;
                        session.inspector_by_key.insert(
                            "wifi",
                            format!(
                                "RSSI {} dBm · Noise {} dBm (SNR {} dB) · Tx {:.0} Mbps · {} ch{}",
                                m.wifi.rssi_dbm,
                                m.wifi.noise_dbm,
                                snr,
                                m.wifi.tx_rate_mbps,
                                strip_control_chars(&m.wifi.phy_mode),
                                strip_control_chars(&m.wifi.channel)
                            ),
                        );
                        (
                            format!(
                                "WiFi ({}{} dBm, {}{})",
                                wifi_iface,
                                m.wifi.rssi_dbm,
                                strip_control_chars(&m.wifi.phy_mode),
                                ch
                            ),
                            Style::default(),
                        )
                    }
                    (false, true) => {
                        if clean_wifi_iface.is_empty() {
                            ("WiFi (scanning…)".into(), PENDING)
                        } else {
                            (format!("WiFi ({clean_wifi_iface} scanning…)"), PENDING)
                        }
                    }
                    (false, false) => {
                        if clean_wifi_iface.is_empty() {
                            ("WiFi (off)".into(), Style::default())
                        } else {
                            (format!("WiFi ({clean_wifi_iface}, off)"), Style::default())
                        }
                    }
                };
                let wifi_eth_bytes = session.bytes_diff(c.wifi_down_bytes, b.wifi_down_bytes);
                let wifi_has_traffic = m.wifi.connected
                    || s.wifi_down.get() > 0.0
                    || s.wifi_up.get() > 0.0
                    || wifi_eth_bytes > 0.0;
                let wifi_fn = if has_wipm {
                    TreeRow::pw
                } else {
                    TreeRow::pw_est
                };
                let wifi_temp = if temps_pending {
                    String::new()
                } else {
                    temp_info("Wireless")
                };
                let wifi_branch = if any_after_wifi {
                    format!("{pc}├─ ")
                } else {
                    format!("{pc}└─ ")
                };
                rows.push(
                    wifi_fn(
                        "wifi",
                        Some("peripherals"),
                        &wifi_branch,
                        &wifi_name,
                        wifi_w,
                        wifi_wh,
                        wifi_style,
                    )
                    .sensors("", &wifi_temp)
                    .with_children(wifi_has_traffic),
                );
                if wifi_has_traffic && is_open("wifi", collapsed) {
                    let down_bps = s.wifi_down.get() as f64;
                    let up_bps = s.wifi_up.get() as f64;
                    session.current_by_key.insert("wifi_down", down_bps);
                    session.current_by_key.insert("wifi_up", up_bps);
                    let wcont = if any_after_wifi {
                        format!("{pc}│  ")
                    } else {
                        format!("{pc}   ")
                    };
                    let r = TreeRow::info(
                        Some("wifi_down"),
                        Some("wifi"),
                        &format!("{wcont}├─ "),
                        "↓ Download",
                        &human_rate(down_bps),
                        &human_bytes(wifi_eth_bytes),
                        DATA_STYLE,
                    );
                    rows.push(r);

                    let r = TreeRow::info(
                        Some("wifi_up"),
                        Some("wifi"),
                        &format!("{wcont}└─ "),
                        "↑ Upload",
                        &human_rate(up_bps),
                        &human_bytes(session.bytes_diff(c.wifi_up_bytes, b.wifi_up_bytes)),
                        DATA_STYLE,
                    );
                    rows.push(r);
                }

                // Bluetooth (single consolidated node with accessory battery % badges)
                if show_bt {
                    let bt_has_devs = !m.bluetooth_devices.is_empty();
                    let bt_bat_summary: Vec<String> = m
                        .bluetooth_devices
                        .iter()
                        .filter(|d| !d.batteries.is_empty())
                        .take(2)
                        .map(|d| {
                            let bstr = d
                                .batteries
                                .iter()
                                .map(|(_, p)| strip_control_chars(p))
                                .collect::<Vec<_>>()
                                .join("/");
                            format!("{} {bstr}", strip_control_chars(&d.name))
                        })
                        .collect();
                    let bt_open = is_open("bluetooth", collapsed);
                    let bt_name = if !bt_open && !bt_bat_summary.is_empty() {
                        format!(
                            "Bluetooth ({} · {})",
                            m.bluetooth_devices.len(),
                            bt_bat_summary.join(", ")
                        )
                    } else if bt_has_devs {
                        format!("Bluetooth ({} devices)", m.bluetooth_devices.len())
                    } else {
                        "Bluetooth".into()
                    };
                    let bt_branch = if any_after_bt {
                        format!("{pc}├─ ")
                    } else {
                        format!("{pc}└─ ")
                    };
                    rows.push(
                        TreeRow::pw_est(
                            "bluetooth",
                            Some("peripherals"),
                            &bt_branch,
                            &bt_name,
                            bt_w,
                            bt_wh,
                            Style::default(),
                        )
                        .with_children(bt_has_devs),
                    );
                    if bt_has_devs && is_open("bluetooth", collapsed) {
                        let bcont = if any_after_bt {
                            format!("{pc}│  ")
                        } else {
                            format!("{pc}   ")
                        };
                        for (i, d) in m.bluetooth_devices.iter().enumerate() {
                            let pfx = if i + 1 == m.bluetooth_devices.len() {
                                format!("{bcont}└─ ")
                            } else {
                                format!("{bcont}├─ ")
                            };
                            let clean_name = strip_control_chars(&d.name);
                            let clean_type = strip_control_chars(&d.minor_type);
                            let bat = d
                                .batteries
                                .iter()
                                .map(|(l, p)| {
                                    if l.is_empty() {
                                        strip_control_chars(p)
                                    } else {
                                        format!(
                                            "{}: {}",
                                            strip_control_chars(l),
                                            strip_control_chars(p)
                                        )
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            let mut label = if clean_type.is_empty() {
                                clean_name
                            } else {
                                format!("{clean_name} {clean_type}")
                            };
                            if !bat.is_empty() {
                                label = format!("{label} [{bat}]");
                            }
                            rows.push(TreeRow::info(
                                Some(bt_dev_key(i)),
                                Some("bluetooth"),
                                &pfx,
                                &label,
                                "",
                                "",
                                DIM,
                            ));
                        }
                    }
                }

                // USB
                if show_usb {
                    let usb_branch = if any_after_usb {
                        format!("{pc}├─ ")
                    } else {
                        format!("{pc}└─ ")
                    };
                    let usb_cont_base = if any_after_usb {
                        format!("{pc}│  ")
                    } else {
                        format!("{pc}   ")
                    };
                    if !usb_active {
                        rows.push(TreeRow::info(
                            Some("usb"),
                            Some("peripherals"),
                            &usb_branch,
                            "USB (no devices)",
                            "",
                            "",
                            DIM,
                        ));
                    } else {
                        let usb_row_fn = if usb_is_measured {
                            TreeRow::pw
                        } else {
                            TreeRow::pw_max
                        };
                        let usb_has_children =
                            !m.usb_devices.is_empty() || !orphan_ports.is_empty();
                        let usb_label = if m.usb_devices.is_empty() && orphan_ports.is_empty() {
                            "USB (unidentified draw)".to_string()
                        } else {
                            let n = m.usb_devices.len() + orphan_ports.len();
                            format!("USB ({n} {})", if n == 1 { "device" } else { "devices" })
                        };
                        rows.push(
                            usb_row_fn(
                                "usb",
                                Some("peripherals"),
                                &usb_branch,
                                &usb_label,
                                usb_total_w,
                                usb_total_wh,
                                Style::default(),
                            )
                            .with_children(usb_has_children),
                        );

                        if usb_has_children && is_open("usb", collapsed) {
                            let mut children_of: HashMap<u32, Vec<usize>> = HashMap::new();
                            let mut top_level: Vec<usize> = Vec::new();
                            for (i, d) in m.usb_devices.iter().enumerate() {
                                if d.parent_location_id == 0 {
                                    top_level.push(i);
                                } else {
                                    children_of.entry(d.parent_location_id).or_default().push(i);
                                }
                            }

                            let orphan_count = orphan_ports.len();
                            let mut stack: Vec<(usize, &'static str, String, usize)> = Vec::new();
                            for (pos, &i) in top_level.iter().enumerate().rev() {
                                stack.push((
                                    i,
                                    "usb",
                                    usb_cont_base.clone(),
                                    (top_level.len() - 1 - pos) + orphan_count,
                                ));
                            }

                            while let Some((i, parent_key, base, siblings_after)) = stack.pop() {
                                let d = &m.usb_devices[i];
                                let is_last = siblings_after == 0;
                                let pfx = if is_last {
                                    format!("{base}└─ ")
                                } else {
                                    format!("{base}├─ ")
                                };
                                let cont = if is_last {
                                    format!("{base}   ")
                                } else {
                                    format!("{base}│  ")
                                };

                                let (watts, is_measured) = if let Some(rp) = pp[i] {
                                    (rp, true)
                                } else {
                                    (d.power_ma.unwrap_or(0) as f32 * 5.0 / 1000.0, false)
                                };
                                let usb_wh_val = if d.location_id != 0 {
                                    session.wh_diff(
                                        c.usb_device_wh.get(&d.location_id).copied().unwrap_or(0.0),
                                        b.usb_device_wh.get(&d.location_id).copied().unwrap_or(0.0),
                                    )
                                } else {
                                    0.0
                                };
                                let key = session.usb_dev_key(d.location_id, i, 0);
                                session.current_by_key.insert(key, watts as f64);

                                if d.location_id != 0 && !session.labels.contains_key(key) {
                                    collapsed.insert(key);
                                }

                                let speed_str = match d.speed {
                                    0 => "1.5Mbps",
                                    1 => "12Mbps",
                                    2 => "480Mbps",
                                    3 => "5Gbps",
                                    4 => "10Gbps",
                                    5 => "20Gbps",
                                    _ => "?",
                                };
                                let pwr_str =
                                    d.power_ma.map(|p| format!(", {p}mA")).unwrap_or_default();
                                let row_fn = if is_measured {
                                    TreeRow::pw
                                } else {
                                    TreeRow::pw_max
                                };
                                // Bytes since the last reset, like every
                                // other total of the session. (The rows are
                                // kept for a device that has moved data
                                // before, so that they do not vanish on `r`.)
                                let (base_read, base_written) = session
                                    .usb_base_bytes
                                    .get(&d.location_id)
                                    .copied()
                                    .unwrap_or((0, 0));
                                // A counter below its base has started over
                                // (the device was plugged in again): all of
                                // it is new.
                                let since = |now: u64, base: u64| {
                                    if now >= base {
                                        now - base
                                    } else {
                                        now
                                    }
                                };
                                let session_read = since(d.bytes_read, base_read);
                                let session_written = since(d.bytes_written, base_written);
                                let has_io = d.bytes_read > 0 || d.bytes_written > 0;
                                let kids = children_of.get(&d.location_id);
                                let dev_has_children =
                                    has_io || kids.is_some_and(|k| !k.is_empty());

                                rows.push(
                                    row_fn(
                                        key,
                                        Some(parent_key),
                                        &pfx,
                                        &format!(
                                            "{} ({speed_str}{pwr_str})",
                                            strip_control_chars(d.name.trim())
                                        ),
                                        watts,
                                        usb_wh_val,
                                        Style::default(),
                                    )
                                    .with_children(dev_has_children),
                                );

                                if dev_has_children && is_open(key, collapsed) {
                                    if has_io {
                                        let (rate_r, rate_w) = if d.location_id != 0 {
                                            c.usb_device_rates
                                                .get(&d.location_id)
                                                .copied()
                                                .unwrap_or((0.0, 0.0))
                                        } else {
                                            (0.0, 0.0)
                                        };
                                        let rkey = session.usb_dev_key(d.location_id, i, 1);
                                        let wkey = session.usb_dev_key(d.location_id, i, 2);
                                        session.current_by_key.insert(rkey, rate_r);
                                        session.current_by_key.insert(wkey, rate_w);
                                        let w_pfx = if kids.is_some_and(|k| !k.is_empty()) {
                                            format!("{cont}├─ ")
                                        } else {
                                            format!("{cont}└─ ")
                                        };
                                        let rr = TreeRow::info(
                                            Some(rkey),
                                            Some(key),
                                            &format!("{cont}├─ "),
                                            "Read",
                                            &human_rate(rate_r),
                                            &human_bytes(session_read as f64),
                                            DATA_STYLE,
                                        );
                                        rows.push(rr);

                                        let wr = TreeRow::info(
                                            Some(wkey),
                                            Some(key),
                                            &w_pfx,
                                            "Write",
                                            &human_rate(rate_w),
                                            &human_bytes(session_written as f64),
                                            DATA_STYLE,
                                        );
                                        rows.push(wr);
                                    }

                                    if let Some(kids) = kids {
                                        for (pos, &ci) in kids.iter().enumerate().rev() {
                                            stack.push((
                                                ci,
                                                key,
                                                cont.clone(),
                                                kids.len() - 1 - pos,
                                            ));
                                        }
                                    }
                                }
                            }

                            let orphan_style = Style::new().add_modifier(Modifier::ITALIC);
                            for (j, &pi) in orphan_ports.iter().enumerate() {
                                let port = &m.usb_power_per_port[pi];
                                let is_last = j + 1 == orphan_ports.len();
                                let pfx = if is_last {
                                    format!("{usb_cont_base}└─ ")
                                } else {
                                    format!("{usb_cont_base}├─ ")
                                };
                                let key = usb_port_key(port.port_index);
                                session.current_by_key.insert(key, port.power_w as f64);
                                let orphan_wh = session.wh_diff(
                                    c.usb_port_wh.get(&port.port_index).copied().unwrap_or(0.0),
                                    b.usb_port_wh.get(&port.port_index).copied().unwrap_or(0.0),
                                );
                                rows.push(TreeRow::pw(
                                    key,
                                    Some("usb"),
                                    &pfx,
                                    &format!("Port {} (unidentified)", port.port_index),
                                    port.power_w,
                                    orphan_wh,
                                    orphan_style,
                                ));
                            }
                        }
                    }
                }

                // 5V System Rail (IO / Retimers)
                if show_rail_5v {
                    session.inspector_by_key.insert(
                        "rail_5v",
                        format!(
                            "PP5V_S2 {:.2}W − Fans {:.2}W − Kbd {:.2}W = {:.2}W (USB-C retimers / HDMI / HID)",
                            m.smc_rails.rail_5v_w, fans_w, kbd_w, rail_5v_w
                        ),
                    );
                    let r5_branch = if show_pcie {
                        format!("{pc}├─ ")
                    } else {
                        format!("{pc}└─ ")
                    };
                    let r5_fn = if r5_exact {
                        TreeRow::pw
                    } else {
                        TreeRow::pw_est
                    };
                    rows.push(r5_fn(
                        "rail_5v",
                        Some("peripherals"),
                        &r5_branch,
                        "5V System Rail (IO)",
                        rail_5v_w,
                        rail_5v_wh,
                        Style::default(),
                    ));
                }

                if show_pcie {
                    rows.push(TreeRow::pw(
                        "pcie",
                        Some("peripherals"),
                        &format!("{pc}└─ "),
                        "Thunderbolt/PCIe",
                        pcie_w,
                        pcie_wh,
                        Style::default(),
                    ));
                }
            }
        }

        // ── Cooling, Audio & Input (Fans, Audio, Keyboard, Trackpad / Palmrest)
        if show_human_io {
            session.inspector_by_key.insert(
                "human_io",
                format!(
                    "Fans {:.2}W · Audio {:.2}W · Keyboard {:.2}W",
                    fans_w, audio_w, kbd_w
                ),
            );
            let hio_fn = if human_io_exact {
                TreeRow::pw
            } else {
                TreeRow::pw_est
            };
            rows.push(
                hio_fn(
                    "human_io",
                    Some("system"),
                    t("human_io"),
                    "Cooling, Audio & Input",
                    human_io_w,
                    human_io_wh,
                    BOLD,
                )
                .with_children(true),
            );

            if is_open("human_io", collapsed) {
                let hc = cont_of("human_io");
                let any_after_fans = show_audio || show_kbd || show_trackpad;
                let any_after_audio = show_kbd || show_trackpad;
                let any_after_kbd = show_trackpad;

                if show_fans {
                    let f_branch = if any_after_fans {
                        format!("{hc}├─ ")
                    } else {
                        format!("{hc}└─ ")
                    };
                    let f_cont = if any_after_fans {
                        format!("{hc}│  ")
                    } else {
                        format!("{hc}   ")
                    };
                    if m.fans.is_empty() {
                        rows.push(TreeRow::pw_est(
                            "fans",
                            Some("human_io"),
                            &f_branch,
                            "Fans (pending…)",
                            0.0,
                            0.0,
                            PENDING,
                        ));
                    } else {
                        let fans_fn = if fans_exact {
                            TreeRow::pw
                        } else {
                            TreeRow::pw_est
                        };
                        rows.push(
                            fans_fn(
                                "fans",
                                Some("human_io"),
                                &f_branch,
                                "Fans",
                                fans_w,
                                fans_wh,
                                Style::default(),
                            )
                            .with_children(true),
                        );
                        if is_open("fans", collapsed) {
                            for (i, fan) in m.fans.iter().enumerate() {
                                let pfx = if i + 1 == m.fans.len() {
                                    format!("{f_cont}└─ ")
                                } else {
                                    format!("{f_cont}├─ ")
                                };
                                let fkey = fan_key(i);
                                let fw = fan.smc_power_w.unwrap_or(fan.estimated_power_w);
                                session.current_by_key.insert(fkey, fw as f64);
                                // Totals are kept per fan id, which stays
                                // the fan's own when another is missing
                                // from a sample.
                                let id = fan.id as usize;
                                let fan_wh_val = if fan.smc_power_w.is_some() {
                                    session.wh_diff(
                                        c.per_fan_smc_wh.get(id).copied().unwrap_or(0.0),
                                        b.per_fan_smc_wh.get(id).copied().unwrap_or(0.0),
                                    )
                                } else {
                                    session.wh_diff(
                                        c.per_fan_wh.get(id).copied().unwrap_or(0.0),
                                        b.per_fan_wh.get(id).copied().unwrap_or(0.0),
                                    )
                                };
                                let fan_fn = if fan.smc_power_w.is_some() {
                                    TreeRow::pw
                                } else {
                                    TreeRow::pw_est
                                };
                                rows.push(fan_fn(
                                    fkey,
                                    Some("fans"),
                                    &pfx,
                                    &format!(
                                        "{} ({:.0}/{:.0} RPM)",
                                        strip_control_chars(&fan.name),
                                        fan.actual_rpm,
                                        fan.max_rpm
                                    ),
                                    fw,
                                    fan_wh_val,
                                    Style::default(),
                                ));
                            }
                        }
                    }
                }

                if show_audio {
                    let audio_status =
                        match (m.audio.device_active, m.audio.playing, m.audio.volume_pct) {
                            (false, _, _) => "off".into(),
                            (_, true, Some(v)) => format!(
                                "{v:.0}% volume{}",
                                if m.audio.muted { " muted" } else { ", playing" }
                            ),
                            (_, true, None) => "playing".into(),
                            (_, false, _) => "idle".into(),
                        };
                    let aud_fn = if audio_measured {
                        TreeRow::pw
                    } else {
                        TreeRow::pw_est
                    };
                    let a_branch = if any_after_audio {
                        format!("{hc}├─ ")
                    } else {
                        format!("{hc}└─ ")
                    };
                    rows.push(aud_fn(
                        "audio",
                        Some("human_io"),
                        &a_branch,
                        &format!("Audio ({audio_status})"),
                        audio_w,
                        audio_wh,
                        Style::default(),
                    ));
                }

                if show_kbd {
                    let kbd_fn = if kbd_measured {
                        TreeRow::pw
                    } else {
                        TreeRow::pw_est
                    };
                    let k_branch = if any_after_kbd {
                        format!("{hc}├─ ")
                    } else {
                        format!("{hc}└─ ")
                    };
                    rows.push(kbd_fn(
                        "keyboard",
                        Some("human_io"),
                        &k_branch,
                        &format!("Keyboard ({:.0}% brightness)", m.keyboard.brightness_pct),
                        kbd_w,
                        kbd_wh,
                        Style::default(),
                    ));
                }

                if show_trackpad {
                    let tp_temp = sensors_envelope(tp_temps.iter().copied());
                    let palm_l = tp_temps.iter().find(|t| t.key == "Ts0P");
                    let palm_r = tp_temps.iter().find(|t| t.key == "Ts1P");
                    let has_tp_children = palm_l.is_some() && palm_r.is_some();

                    let mut r = TreeRow::info(
                        Some("trackpad"),
                        Some("human_io"),
                        &format!("{hc}└─ "),
                        "Trackpad / Palmrest",
                        "",
                        "",
                        Style::default().fg(LOW_POWER_GREEN),
                    )
                    .with_children(has_tp_children);
                    r.temp = tp_temp;
                    rows.push(r);

                    if has_tp_children && is_open("trackpad", collapsed) {
                        let tc = format!("{hc}   ");
                        if let Some(l_temp) = palm_l {
                            let mut r = TreeRow::info(
                                Some("tp_module"),
                                Some("trackpad"),
                                &format!("{tc}├─ "),
                                "Sensor 0 (Ts0P)",
                                "",
                                "",
                                Style::default().fg(LOW_POWER_GREEN),
                            );
                            r.temp = sensor_temp(l_temp);
                            rows.push(r);
                        }
                        if let Some(r_temp) = palm_r {
                            let mut r = TreeRow::info(
                                Some("tp_surface"),
                                Some("trackpad"),
                                &format!("{tc}└─ "),
                                "Sensor 1 (Ts1P)",
                                "",
                                "",
                                Style::default().fg(LOW_POWER_GREEN),
                            );
                            r.temp = sensor_temp(r_temp);
                            rows.push(r);
                        }
                    }
                }
            }
        }

        // ── Rest of System
        if show_rest {
            session.inspector_by_key.insert(
                "rest_of_sys",
                "Upstream 13V→3.8V main buck converter & Always-On board residual".into(),
            );
            rows.push(TreeRow::pw_est(
                "rest_of_sys",
                Some("system"),
                t("rest_of_sys"),
                "Rest of System",
                rest_w,
                rest_wh,
                DIM,
            ));
        }
    }

    // Populate far-left `%` column across all Hardware rows from cumulative `sys_wh`
    // (falling back to instantaneous `sys_w` only at `t = 0` before any Wh accumulates).
    let hw_end = rows.len();
    if sys_wh > 1e-6 {
        for r in &mut rows[hw_start..hw_end] {
            if r.pct.is_empty() {
                if let Some((wh, _)) = r.wh_for_pct {
                    if wh > 0.0 {
                        r.pct = fmt_pct((wh / sys_wh * 100.0) as f32);
                    }
                }
            }
        }
    } else if sys_w > 0.05 {
        for r in &mut rows[hw_start..hw_end] {
            if r.pct.is_empty() {
                if let Some((_, w)) = r.wh_for_pct {
                    if w > 0.0 {
                        r.pct = fmt_pct(w / sys_w * 100.0);
                    }
                }
            }
        }
    }

    // ── Software (Power / Memory / Disk / Network / Wakeups + Tree Grouping + Search)
    rows.push(TreeRow::section(SectionKind::Software(cfg.sw_mode)));
    let all_sw_energy = (m.all_procs_energy_mj - session.proc_total_baseline).max(0.0);
    let all_sw_disk = m
        .all_procs_disk_bytes
        .saturating_sub(session.proc_disk_total_baseline);
    let all_sw_net = m
        .all_procs_net_bytes
        .saturating_sub(session.proc_net_total_baseline);
    let all_sw_wk = m
        .all_procs_wakeups
        .saturating_sub(session.proc_wakeups_total_baseline);
    let total_ram_bytes = if m.dram_gb > 0 {
        m.dram_gb as f64 * 1073741824.0
    } else {
        m.all_procs_mem_bytes as f64
    };
    let used_ram_bytes = if m.mem_used_gb > 0.0 {
        m.mem_used_gb as f64 * 1073741824.0
    } else {
        m.all_procs_mem_bytes as f64
    };

    session
        .current_by_key
        .insert("software", m.all_procs_power_w as f64);
    session
        .current_by_key
        .insert("software_mem", used_ram_bytes);
    session
        .current_by_key
        .insert("software_disk", m.all_procs_disk_bps);
    session
        .current_by_key
        .insert("software_net", m.all_procs_net_bps);
    session
        .current_by_key
        .insert("software_wk", m.all_procs_wakeups_per_sec);

    let sw_inspector = format!(
        "Pwr {} · Mem {} · Disk {} · Net {} · Wake {} · Pressure: {}",
        fmt_adaptive_power_est(m.all_procs_power_w).trim(),
        if m.dram_gb > 0 {
            format!("{:.1}/{} GB", m.mem_used_gb, m.dram_gb)
        } else {
            human_bytes(used_ram_bytes)
        },
        human_rate(m.all_procs_disk_bps).trim(),
        human_rate(m.all_procs_net_bps).trim(),
        fmt_wakeups_rate(m.all_procs_wakeups_per_sec).trim(),
        m.mem_pressure.label()
    );
    for sk in [
        "software",
        "software_mem",
        "software_disk",
        "software_net",
        "software_wk",
    ] {
        session.inspector_by_key.insert(sk, sw_inspector.clone());
    }

    let hidden_note = if m.unreadable_process_count > 0 {
        format!(", {} sys hidden", m.unreadable_process_count)
    } else {
        String::new()
    };
    let sort_lbl = cfg.proc_slice.label_for(cfg.sw_mode);
    let sw_header_label = format!("All Processes (by {sort_lbl}{hidden_note})");

    let sw_pwr_denom = (m.all_procs_power_w as f64).max(1e-9);
    let sw_mj_denom = all_sw_energy;
    let sw_pct = |mode: SoftwareMode,
                  pwr: f32,
                  adj_mj: f64,
                  mem_b: u64,
                  d_bps: f64,
                  d_tot: u64,
                  n_bps: f64,
                  n_tot: u64,
                  w_ps: f64,
                  w_tot: u64|
     -> String {
        match mode {
            SoftwareMode::Power => {
                if sw_mj_denom > 1e-3 && adj_mj > 0.0 {
                    fmt_pct((adj_mj / sw_mj_denom * 100.0) as f32)
                } else if sw_mj_denom <= 1e-3 && sw_pwr_denom > 1e-6 && pwr > 0.0 {
                    fmt_pct((pwr as f64 / sw_pwr_denom * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Memory => {
                if total_ram_bytes > 0.0 && mem_b > 0 {
                    fmt_pct((mem_b as f64 / total_ram_bytes * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Disk => {
                if all_sw_disk > 0 && d_tot > 0 {
                    fmt_pct((d_tot as f64 / all_sw_disk as f64 * 100.0) as f32)
                } else if all_sw_disk == 0 && m.all_procs_disk_bps > 1.0 && d_bps > 0.0 {
                    fmt_pct((d_bps / m.all_procs_disk_bps * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Network => {
                if all_sw_net > 0 && n_tot > 0 {
                    fmt_pct((n_tot as f64 / all_sw_net as f64 * 100.0) as f32)
                } else if all_sw_net == 0 && m.all_procs_net_bps > 1.0 && n_bps > 0.0 {
                    fmt_pct((n_bps / m.all_procs_net_bps * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Wakeups => {
                if all_sw_wk > 0 && w_tot > 0 {
                    fmt_pct((w_tot as f64 / all_sw_wk as f64 * 100.0) as f32)
                } else if all_sw_wk == 0 && m.all_procs_wakeups_per_sec > 0.1 && w_ps > 0.0 {
                    fmt_pct((w_ps / m.all_procs_wakeups_per_sec * 100.0) as f32)
                } else {
                    String::new()
                }
            }
        }
    };

    let sw_row = match cfg.sw_mode {
        SoftwareMode::Power => {
            let sw_color = power_color(m.all_procs_power_w);
            let sw_wh = all_sw_energy / 3600.0 / 1000.0;
            let mut r = TreeRow::pw_est(
                "software",
                None,
                "",
                &sw_header_label,
                m.all_procs_power_w + 0.0,
                sw_wh,
                Style::default().fg(sw_color).add_modifier(Modifier::BOLD),
            );
            r.wh_for_pct = None;
            r.pct = if sw_wh > 0.0 || m.all_procs_power_w > 0.0 {
                "100%".into()
            } else {
                String::new()
            };
            r.current = fmt_adaptive_power_est(m.all_procs_power_w);
            r.current_style = Style::default().fg(sw_color);
            r
        }
        SoftwareMode::Memory => {
            session
                .labels
                .insert("software_mem", "All Processes [Memory]".into());
            let swap_bps = m.swap_in_bps + m.swap_out_bps;
            let cur_str = if swap_bps >= 512.0 {
                format!("swp {}", fmt_axis_rate(swap_bps))
            } else {
                fmt_signed_rate(m.all_procs_mem_delta_bps)
            };
            let tot_str = if m.dram_gb > 0 {
                format!("{:.1}/{} GB", m.mem_used_gb, m.dram_gb)
            } else {
                human_bytes(used_ram_bytes)
            };
            let mut r = TreeRow::info(
                Some("software"),
                None,
                "",
                &sw_header_label,
                &cur_str,
                &tot_str,
                MEM_STYLE.add_modifier(Modifier::BOLD),
            );
            r.pct = if total_ram_bytes > 0.0 && used_ram_bytes > 0.0 {
                fmt_pct((used_ram_bytes / total_ram_bytes * 100.0) as f32)
            } else {
                String::new()
            };
            r.current_style = MEM_STYLE;
            r.chart_key = Some("software_mem");
            r
        }
        SoftwareMode::Disk => {
            session
                .labels
                .insert("software_disk", "All Processes [Disk]".into());
            let mut r = TreeRow::info(
                Some("software"),
                None,
                "",
                &sw_header_label,
                &human_rate(m.all_procs_disk_bps),
                &human_bytes(all_sw_disk as f64),
                DATA_STYLE.add_modifier(Modifier::BOLD),
            );
            if m.all_procs_disk_bps > 0.0 || all_sw_disk > 0 {
                r.pct = "100%".into();
            }
            r.current_style = DATA_STYLE;
            r.chart_key = Some("software_disk");
            r
        }
        SoftwareMode::Network => {
            session
                .labels
                .insert("software_net", "All Processes [Net]".into());
            let mut r = TreeRow::info(
                Some("software"),
                None,
                "",
                &sw_header_label,
                &human_rate(m.all_procs_net_bps),
                &human_bytes(all_sw_net as f64),
                DATA_STYLE.add_modifier(Modifier::BOLD),
            );
            if m.all_procs_net_bps > 0.0 || all_sw_net > 0 {
                r.pct = "100%".into();
            }
            r.current_style = DATA_STYLE;
            r.chart_key = Some("software_net");
            r
        }
        SoftwareMode::Wakeups => {
            session
                .labels
                .insert("software_wk", "All Processes [Wakeups]".into());
            let mut r = TreeRow::info(
                Some("software"),
                None,
                "",
                &sw_header_label,
                &fmt_wakeups_rate(m.all_procs_wakeups_per_sec),
                &fmt_count(all_sw_wk),
                WAKEUP_STYLE.add_modifier(Modifier::BOLD),
            );
            if m.all_procs_wakeups_per_sec > 0.0 || all_sw_wk > 0 {
                r.pct = "100%".into();
            }
            r.current_style = WAKEUP_STYLE;
            r.chart_key = Some("software_wk");
            r
        }
    }
    .with_children(true);
    let sw_row_idx = rows.len();
    rows.push(sw_row);

    let low_tier_lbl = m
        .cpu_tier_names
        .first()
        .map(|s| format!("{s} CPU"))
        .unwrap_or_else(|| "E-CPU".into());
    let high_tier_lbl = m
        .cpu_tier_names
        .get(1)
        .map(|s| format!("{s} CPU"))
        .unwrap_or_else(|| "P-CPU".into());
    let cpu_tier_labels = (high_tier_lbl.as_str(), low_tier_lbl.as_str());

    if is_open("software", collapsed) {
        let procs = active_process_slice_source(m);
        let synthetic = m.process_candidates.is_empty();
        if procs.is_empty() {
            rows.push(TreeRow::info(
                Some("sw_collecting"),
                Some("software"),
                "",
                "(collecting…)",
                "",
                "",
                PENDING,
            ));
        } else {
            let self_pid = std::process::id() as i32;
            let needle = cfg.filter.trim().to_lowercase();
            let by_pid: HashMap<i32, &ProcessPower> = procs.iter().map(|p| (p.pid, p)).collect();

            let all_pms: Vec<ProcMetrics> = procs
                .iter()
                .map(|p| {
                    let clean_name = strip_control_chars(&p.name);
                    let detail_tag = if !p.window_title.is_empty() {
                        strip_control_chars(&p.window_title)
                    } else {
                        strip_control_chars(&p.context)
                    };
                    let (root_pid, group_name) = resolve_slice_group_root(p, &by_pid);
                    let base_e = session.proc_baseline.get(&p.pid).copied().unwrap_or(0.0);
                    let base_res = session
                        .proc_base_res
                        .get(&p.pid)
                        .copied()
                        .unwrap_or([0.0; 5]);
                    let base_d = session
                        .proc_base_disk
                        .get(&p.pid)
                        .copied()
                        .unwrap_or((0, 0));
                    let base_n = session.proc_base_net.get(&p.pid).copied().unwrap_or((0, 0));
                    let base_wk = session.proc_base_wakeups.get(&p.pid).copied().unwrap_or(0);
                    let raw_dr = if synthetic && p.session_disk_read_bytes == 0 {
                        p.disk_read_bytes
                    } else {
                        p.session_disk_read_bytes
                    };
                    let raw_dw = if synthetic && p.session_disk_write_bytes == 0 {
                        p.disk_write_bytes
                    } else {
                        p.session_disk_write_bytes
                    };
                    let raw_rx = if synthetic && p.session_net_rx_bytes == 0 {
                        p.net_rx_bytes
                    } else {
                        p.session_net_rx_bytes
                    };
                    let raw_tx = if synthetic && p.session_net_tx_bytes == 0 {
                        p.net_tx_bytes
                    } else {
                        p.session_net_tx_bytes
                    };
                    let (no_sleep, assert_summary) = match sleep_map.get(&p.pid) {
                        Some(list) => (true, list.join("+")),
                        None => (false, String::new()),
                    };
                    let adj_endpoints: Vec<NetEndpoint> = p
                        .net_endpoints
                        .iter()
                        .filter_map(|ep| {
                            let base_ep = session
                                .proc_base_endpoints
                                .get(&(p.pid, ep.host.clone()))
                                .copied()
                                .unwrap_or((0, 0));
                            let erx = ep
                                .session_rx_bytes
                                .saturating_add(0)
                                .saturating_sub(base_ep.0);
                            let etx = ep
                                .session_tx_bytes
                                .saturating_add(0)
                                .saturating_sub(base_ep.1);
                            let rx_bps = if p.alive { ep.rx_bps } else { 0.0 };
                            let tx_bps = if p.alive { ep.tx_bps } else { 0.0 };
                            (erx > 0 || etx > 0 || rx_bps + tx_bps > 0.0).then(|| NetEndpoint {
                                host: strip_control_chars(&ep.host),
                                rx_bps,
                                tx_bps,
                                session_rx_bytes: erx,
                                session_tx_bytes: etx,
                            })
                        })
                        .collect();
                    let session_ep_rx: u64 = adj_endpoints.iter().map(|e| e.session_rx_bytes).sum();
                    let session_ep_tx: u64 = adj_endpoints.iter().map(|e| e.session_tx_bytes).sum();
                    let ep_rx_bps_sum: f64 = adj_endpoints.iter().map(|e| e.rx_bps).sum();
                    let ep_tx_bps_sum: f64 = adj_endpoints.iter().map(|e| e.tx_bps).sum();
                    let session_rx = raw_rx.saturating_sub(base_n.0).max(session_ep_rx);
                    let session_tx = raw_tx.saturating_sub(base_n.1).max(session_ep_tx);
                    let net_rx_bps = if p.alive {
                        p.net_rx_bps.max(ep_rx_bps_sum)
                    } else {
                        0.0
                    };
                    let net_tx_bps = if p.alive {
                        p.net_tx_bps.max(ep_tx_bps_sum)
                    } else {
                        0.0
                    };
                    let net_bps = net_rx_bps + net_tx_bps;
                    ProcMetrics {
                        p,
                        clean_name,
                        detail_tag,
                        root_pid,
                        group_name,
                        adj_mj: (p.energy_mj - base_e).max(0.0),
                        adj_pcpu_mj: (p.pcpu_energy_mj - base_res[0]).max(0.0),
                        adj_ecpu_mj: (p.ecpu_energy_mj - base_res[1]).max(0.0),
                        adj_gpu_mj: (p.gpu_energy_mj - base_res[2]).max(0.0),
                        adj_dram_mj: (p.dram_energy_mj - base_res[3]).max(0.0),
                        adj_ssd_mj: (p.ssd_energy_mj - base_res[4]).max(0.0),
                        session_dr: raw_dr.saturating_sub(base_d.0),
                        session_dw: raw_dw.saturating_sub(base_d.1),
                        session_rx,
                        session_tx,
                        adj_endpoints,
                        session_wk: p.session_wakeups.saturating_sub(base_wk),
                        session_pkg_wk: p.session_pkg_wakeups.saturating_sub(
                            session
                                .proc_base_pkg_wakeups
                                .get(&p.pid)
                                .copied()
                                .unwrap_or(0),
                        ),
                        session_pageins: p.session_pageins.saturating_sub(
                            session.proc_base_pageins.get(&p.pid).copied().unwrap_or(0),
                        ),
                        disk_bps: p.disk_read_bps + p.disk_write_bps,
                        net_rx_bps,
                        net_tx_bps,
                        net_bps,
                        no_sleep,
                        assert_summary,
                    }
                })
                .collect();

            let matches_needle = |pm: &ProcMetrics<'_>| -> bool {
                if needle.is_empty() {
                    return true;
                }
                let pid_s = pm.p.pid.to_string();
                let rpid_s = pm.root_pid.to_string();
                pm.clean_name.to_lowercase().contains(&needle)
                    || pm.group_name.to_lowercase().contains(&needle)
                    || pm.detail_tag.to_lowercase().contains(&needle)
                    || pid_s.contains(&needle)
                    || rpid_s.contains(&needle)
                    || pm
                        .adj_endpoints
                        .iter()
                        .any(|ep| ep.host.to_lowercase().contains(&needle))
            };

            let passes_default_filter = |pm: &ProcMetrics<'_>| -> bool {
                if !matches_needle(pm) {
                    return false;
                }
                if cfg.quiet && !pm.p.alive {
                    return false;
                }
                let (rate, total) = pm.mode_pair(cfg.sw_mode);
                if cfg.quiet && rate <= 0.001 && !pm.no_sleep {
                    return false;
                }
                match cfg.proc_slice {
                    ProcessSlice::Cumulative => total > 0.0 || !needle.is_empty(),
                    ProcessSlice::Power | ProcessSlice::Name => {
                        rate > 0.0 || total > 0.0 || !needle.is_empty()
                    }
                }
            };

            let mut filtered_procs: Vec<ProcMetrics> = Vec::with_capacity(all_pms.len());
            let mut omitted_pms: Vec<ProcMetrics> = Vec::new();
            for pm in all_pms {
                let default_ok = passes_default_filter(&pm);
                let keep_exact_pid =
                    !default_ok && cfg.keep_pid == Some(pm.p.pid) && matches_needle(&pm);
                if default_ok || keep_exact_pid {
                    forced_keep_used |= keep_exact_pid;
                    filtered_procs.push(pm);
                } else {
                    omitted_pms.push(pm);
                }
            }

            // If the user's currently selected app/group has 0 activity on this tab
            // (so none of its processes passed the default filter), include ONLY that
            // selected app/process with zeros so tab switches never drop selection!
            if let Some(kr) = cfg.keep_root_pid.filter(|&r| r != 0) {
                let already_present = filtered_procs
                    .iter()
                    .any(|pm| pm.root_pid == kr || pm.p.pid == kr);
                if !already_present {
                    if cfg.grouped {
                        let any_alive = omitted_pms
                            .iter()
                            .any(|pm| pm.root_pid == kr && pm.p.alive && matches_needle(pm));
                        let (kept, rest): (Vec<_>, Vec<_>) =
                            omitted_pms.into_iter().partition(|pm| {
                                pm.root_pid == kr
                                    && matches_needle(pm)
                                    && (!any_alive || pm.p.alive)
                            });
                        forced_keep_used |= !kept.is_empty();
                        filtered_procs.extend(kept);
                        omitted_pms = rest;
                    } else if let Some(pos) = omitted_pms
                        .iter()
                        .position(|pm| pm.p.pid == kr && matches_needle(pm))
                        .or_else(|| {
                            omitted_pms
                                .iter()
                                .position(|pm| pm.root_pid == kr && matches_needle(pm))
                        })
                    {
                        forced_keep_used = true;
                        filtered_procs.push(omitted_pms.swap_remove(pos));
                    }
                }
            }

            let cmp_metrics = |a_rate: f64,
                               a_tot: f64,
                               a_name: &str,
                               a_id: i32,
                               b_rate: f64,
                               b_tot: f64,
                               b_name: &str,
                               b_id: i32| {
                match cfg.proc_slice {
                    ProcessSlice::Power => b_rate
                        .total_cmp(&a_rate)
                        .then_with(|| b_tot.total_cmp(&a_tot))
                        .then_with(|| a_id.cmp(&b_id)),
                    ProcessSlice::Cumulative => b_tot
                        .total_cmp(&a_tot)
                        .then_with(|| b_rate.total_cmp(&a_rate))
                        .then_with(|| a_id.cmp(&b_id)),
                    ProcessSlice::Name => cmp_names_ci(a_name, b_name)
                        .then_with(|| b_tot.total_cmp(&a_tot))
                        .then_with(|| a_id.cmp(&b_id)),
                }
            };

            if filtered_procs.is_empty() {
                let empty_msg = if !needle.is_empty() {
                    format!("(no processes matching {:?})", cfg.filter)
                } else {
                    match cfg.sw_mode {
                        SoftwareMode::Power => "(no process energy recorded yet)".into(),
                        SoftwareMode::Memory => "(no process memory footprint recorded)".into(),
                        SoftwareMode::Disk => "(no process disk I/O in this session)".into(),
                        SoftwareMode::Network => "(no process network I/O in this session)".into(),
                        SoftwareMode::Wakeups => "(no package wakeups in this session)".into(),
                    }
                };
                rows.push(TreeRow::info(
                    Some("sw_empty"),
                    Some("software"),
                    "└─ ",
                    &empty_msg,
                    "",
                    "",
                    DIM,
                ));
            } else if cfg.grouped {
                struct AppGroup<'a> {
                    root_pid: i32,
                    name: String,
                    ctx_summary: String,
                    members: Vec<&'a ProcMetrics<'a>>,
                    rate: f64,
                    total: f64,
                    mem_bytes: u64,
                    mem_delta_bps: f64,
                    power_w: f32,
                    adj_mj: f64,
                    disk_bps: f64,
                    disk_bytes: u64,
                    net_rx_bps: f64,
                    net_tx_bps: f64,
                    net_bps: f64,
                    net_rx_bytes: u64,
                    net_tx_bytes: u64,
                    net_bytes: u64,
                    wk_ps: f64,
                    wk_total: u64,
                    any_alive: bool,
                    any_self: bool,
                    any_no_sleep: bool,
                    window_pid: Option<i32>,
                    /// All processes of the app, listed below it or not.
                    proc_count: usize,
                }

                let mut by_group: HashMap<i32, Vec<&ProcMetrics>> = HashMap::new();
                for pm in &filtered_procs {
                    by_group.entry(pm.root_pid).or_default().push(pm);
                }
                // Members that are not listed (nothing to show in this tab,
                // or hidden by quiet mode) still belong to their app. Its
                // totals are those of all its processes that the search
                // matches, so that they do not change with the tab or with
                // quiet mode, and agree with the app's charts, which are fed
                // from all of its processes.
                let mut unlisted_by_group: HashMap<i32, Vec<&ProcMetrics>> = HashMap::new();
                for pm in omitted_pms.iter().filter(|pm| matches_needle(pm)) {
                    unlisted_by_group.entry(pm.root_pid).or_default().push(pm);
                }

                let mut groups: Vec<AppGroup> = by_group
                    .into_iter()
                    .map(|(root_pid, mut members)| {
                        let name = members
                            .iter()
                            .find(|pm| pm.p.pid == root_pid)
                            .map(|pm| pm.group_name.clone())
                            .unwrap_or_else(|| members[0].group_name.clone());
                        members.sort_by(|a, b| {
                            let a_is_root = a.p.pid == root_pid;
                            let b_is_root = b.p.pid == root_pid;
                            b_is_root.cmp(&a_is_root).then_with(|| {
                                let (ar, at) = a.mode_pair(cfg.sw_mode);
                                let (br, bt) = b.mode_pair(cfg.sw_mode);
                                cmp_metrics(
                                    ar,
                                    at,
                                    &a.clean_name,
                                    a.p.pid,
                                    br,
                                    bt,
                                    &b.clean_name,
                                    b.p.pid,
                                )
                            })
                        });

                        let mut tags: Vec<String> = Vec::new();
                        let mut win_total = 0u16;
                        for m_it in &members {
                            win_total = win_total.saturating_add(m_it.p.window_count);
                            if !m_it.detail_tag.is_empty()
                                && !is_generic_helper_context(&m_it.detail_tag)
                            {
                                let base_ws = m_it
                                    .detail_tag
                                    .split(" · ")
                                    .next()
                                    .unwrap_or(&m_it.detail_tag)
                                    .trim();
                                if !base_ws.is_empty()
                                    && !tags.iter().any(|t| t.eq_ignore_ascii_case(base_ws))
                                    && tags.len() < 3
                                {
                                    tags.push(base_ws.to_string());
                                }
                            }
                        }
                        let mut ctx_summary = if !tags.is_empty() {
                            format!(" · {}", tags.join(", "))
                        } else if win_total > 0 {
                            format!(" · {win_total} win")
                        } else {
                            String::new()
                        };
                        if !needle.is_empty()
                            && !name.to_lowercase().contains(&needle)
                            && !ctx_summary.to_lowercase().contains(&needle)
                            && !root_pid.to_string().contains(&needle)
                        {
                            if let Some(hit) = members.iter().find_map(|m_it| {
                                if m_it.clean_name.to_lowercase().contains(&needle) {
                                    Some(m_it.clean_name.as_str())
                                } else if m_it.detail_tag.to_lowercase().contains(&needle) {
                                    Some(m_it.detail_tag.as_str())
                                } else {
                                    m_it.adj_endpoints
                                        .iter()
                                        .find(|ep| ep.host.to_lowercase().contains(&needle))
                                        .map(|ep| ep.host.as_str())
                                }
                            }) {
                                if ctx_summary.is_empty() {
                                    ctx_summary = format!(" · {hit}");
                                } else {
                                    ctx_summary.push_str(&format!(", {hit}"));
                                }
                            }
                        }

                        let mut g = AppGroup {
                            root_pid,
                            name,
                            ctx_summary,
                            rate: 0.0,
                            total: 0.0,
                            mem_bytes: 0,
                            mem_delta_bps: 0.0,
                            power_w: 0.0,
                            adj_mj: 0.0,
                            disk_bps: 0.0,
                            disk_bytes: 0,
                            net_rx_bps: 0.0,
                            net_tx_bps: 0.0,
                            net_bps: 0.0,
                            net_rx_bytes: 0,
                            net_tx_bytes: 0,
                            net_bytes: 0,
                            wk_ps: 0.0,
                            wk_total: 0,
                            any_alive: false,
                            any_self: false,
                            any_no_sleep: false,
                            window_pid: None,
                            members: Vec::new(),
                            proc_count: 0,
                        };
                        let unlisted = unlisted_by_group
                            .get(&root_pid)
                            .map_or(&[][..], Vec::as_slice);
                        g.proc_count = members.len() + unlisted.len();
                        for m_it in members.iter().chain(unlisted) {
                            let (mr, mt) = m_it.mode_pair(cfg.sw_mode);
                            g.rate += mr;
                            g.total += mt;
                            if m_it.p.alive {
                                g.mem_bytes += m_it.p.phys_mem_bytes;
                                g.mem_delta_bps += m_it.p.mem_delta_bps;
                                g.any_alive = true;
                                if m_it.p.window_count > 0
                                    && (g.window_pid.is_none() || m_it.p.pid == root_pid)
                                {
                                    g.window_pid = Some(m_it.p.pid);
                                }
                            }
                            g.power_w += m_it.p.power_w;
                            g.adj_mj += m_it.adj_mj;
                            g.disk_bps += m_it.disk_bps;
                            g.disk_bytes += m_it.session_dr + m_it.session_dw;
                            g.net_rx_bps += m_it.net_rx_bps;
                            g.net_tx_bps += m_it.net_tx_bps;
                            g.net_bps += m_it.net_bps;
                            g.net_rx_bytes += m_it.session_rx;
                            g.net_tx_bytes += m_it.session_tx;
                            g.net_bytes += m_it.session_rx + m_it.session_tx;
                            g.wk_ps += m_it.p.wakeups_per_sec;
                            g.wk_total += m_it.session_wk;
                            g.any_self |= m_it.p.pid == self_pid;
                            g.any_no_sleep |= m_it.no_sleep;
                        }
                        g.members = members;
                        g
                    })
                    .collect();

                groups.sort_by(|a, b| {
                    let a_disp = if a.members.len() == 1 {
                        a.members[0].clean_name.as_str()
                    } else {
                        a.name.as_str()
                    };
                    let b_disp = if b.members.len() == 1 {
                        b.members[0].clean_name.as_str()
                    } else {
                        b.name.as_str()
                    };
                    cmp_metrics(
                        a.rate, a.total, a_disp, a.root_pid, b.rate, b.total, b_disp, b.root_pid,
                    )
                });
                let shown = groups.len();
                let noun = if shown == 1 { "app" } else { "apps" };
                rows[sw_row_idx].label =
                    format!("All Processes ({shown} {noun} · by {sort_lbl}{hidden_note})");

                let proc_emit_ctx = ProcEmitCtx {
                    sw_mode: cfg.sw_mode,
                    proc_slice: cfg.proc_slice,
                    quiet: cfg.quiet,
                    self_pid,
                    cpu_tier_labels,
                    sw_pwr_denoms: (sw_mj_denom, sw_pwr_denom),
                    sw_net_denoms: (all_sw_net as f64, m.all_procs_net_bps),
                };

                for (gi, g) in groups.iter().enumerate() {
                    let is_last_top = gi + 1 == groups.len();
                    if g.members.len() == 1 {
                        let pm0 = g.members[0];
                        let pct_s = sw_pct(
                            cfg.sw_mode,
                            pm0.p.power_w,
                            pm0.adj_mj,
                            if pm0.p.alive { pm0.p.phys_mem_bytes } else { 0 },
                            pm0.disk_bps,
                            pm0.session_dr + pm0.session_dw,
                            pm0.net_bps,
                            pm0.session_rx + pm0.session_tx,
                            pm0.p.wakeups_per_sec,
                            pm0.session_wk,
                        );
                        emit_single_process_row(
                            &mut TreeSink {
                                rows: &mut rows,
                                session,
                                collapsed,
                            },
                            &proc_emit_ctx,
                            pct_s,
                            pm0,
                            TreeBranch {
                                parent: "software",
                                pfx: if is_last_top { "└─ " } else { "├─ " },
                                cont: if is_last_top { "   " } else { "│  " },
                            },
                        );
                        continue;
                    }

                    let row_key = session.app_group_key(g.root_pid, 0);
                    if !session.labels.contains_key(row_key) {
                        collapsed.insert(row_key);
                    }
                    let pwr_ck = session.app_group_key(g.root_pid, 1);
                    let dsk_ck = session.app_group_key(g.root_pid, 2);
                    let net_ck = session.app_group_key(g.root_pid, 3);
                    let wk_ck = session.app_group_key(g.root_pid, 4);
                    let mem_ck = session.app_group_key(g.root_pid, 5);

                    let sleep_tag = if g.any_no_sleep { " [no-sleep]" } else { "" };
                    let dead_tag = if !g.any_alive { " [dead]" } else { "" };
                    let glabel = if g.root_pid > 0 {
                        format!(
                            "{}{} (pid {}, {} procs){}{}",
                            g.name, g.ctx_summary, g.root_pid, g.proc_count, sleep_tag, dead_tag
                        )
                    } else {
                        format!(
                            "{}{} ({} procs){}{}",
                            g.name, g.ctx_summary, g.proc_count, sleep_tag, dead_tag
                        )
                    };

                    session.current_by_key.insert(pwr_ck, g.power_w as f64);
                    session.current_by_key.insert(mem_ck, g.mem_bytes as f64);
                    session.current_by_key.insert(dsk_ck, g.disk_bps);
                    session.current_by_key.insert(net_ck, g.net_bps);
                    session.current_by_key.insert(wk_ck, g.wk_ps);
                    session.labels.insert(pwr_ck, glabel.clone());
                    session.labels.insert(mem_ck, format!("{glabel} [Memory]"));
                    session.labels.insert(dsk_ck, format!("{glabel} [Disk]"));
                    session.labels.insert(net_ck, format!("{glabel} [Net]"));
                    session.labels.insert(wk_ck, format!("{glabel} [Wakeups]"));

                    let g_lock_prefix = if g.any_no_sleep {
                        "Lock: Sleep · "
                    } else {
                        ""
                    };
                    let g_inspector = format!(
                        "{g_lock_prefix}Mem {} ({}) · Pwr {} · Disk {} ({}) · Net {} ({}) · Wake {} ({})",
                        human_bytes(g.mem_bytes as f64),
                        fmt_signed_rate(g.mem_delta_bps),
                        fmt_adaptive_power_est(g.power_w).trim(),
                        human_rate(g.disk_bps).trim(),
                        human_bytes(g.disk_bytes as f64),
                        human_rate(g.net_bps).trim(),
                        human_bytes(g.net_bytes as f64),
                        fmt_wakeups_rate(g.wk_ps).trim(),
                        fmt_count(g.wk_total)
                    );
                    for ck in [row_key, pwr_ck, mem_ck, dsk_ck, net_ck, wk_ck] {
                        session.inspector_by_key.insert(ck, g_inspector.clone());
                    }

                    let pfx = if is_last_top { "└─ " } else { "├─ " };
                    let mut gr = match cfg.sw_mode {
                        SoftwareMode::Power => {
                            let is_self = g.any_alive && g.any_self;
                            let color = if !g.any_alive {
                                Color::DarkGray
                            } else if is_self {
                                SELF_PROC_COLOR
                            } else {
                                power_color(g.power_w)
                            };
                            let st = if is_self {
                                Style::default().fg(color).add_modifier(Modifier::BOLD)
                            } else {
                                Style::default().fg(color)
                            };
                            let mut r = TreeRow::pw_est(
                                row_key,
                                Some("software"),
                                pfx,
                                &glabel,
                                g.power_w,
                                g.adj_mj / 3600.0 / 1000.0,
                                st,
                            );
                            r.wh_for_pct = None;
                            r.chart_key = Some(pwr_ck);
                            r.current = fmt_adaptive_power_est(g.power_w);
                            r.current_style = st;
                            r
                        }
                        SoftwareMode::Memory => {
                            let is_self = g.any_alive && g.any_self;
                            let st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                Style::default()
                                    .fg(SELF_PROC_COLOR)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                MEM_STYLE
                            };
                            let cur_st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                st
                            } else {
                                MEM_STYLE
                            };
                            let mut r = TreeRow::info(
                                Some(row_key),
                                Some("software"),
                                pfx,
                                &glabel,
                                &fmt_signed_rate(g.mem_delta_bps),
                                &human_bytes(g.mem_bytes as f64),
                                st,
                            );
                            r.current_style = cur_st;
                            r.chart_key = Some(mem_ck);
                            r
                        }
                        SoftwareMode::Disk => {
                            let is_self = g.any_alive && g.any_self;
                            let st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                Style::default()
                                    .fg(SELF_PROC_COLOR)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                DATA_STYLE
                            };
                            let cur_st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                st
                            } else {
                                DATA_STYLE
                            };
                            let mut r = TreeRow::info(
                                Some(row_key),
                                Some("software"),
                                pfx,
                                &glabel,
                                &human_rate(g.disk_bps),
                                &human_bytes(g.disk_bytes as f64),
                                st,
                            );
                            r.current_style = cur_st;
                            r.chart_key = Some(dsk_ck);
                            r
                        }
                        SoftwareMode::Network => {
                            let is_self = g.any_alive && g.any_self;
                            let st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                Style::default()
                                    .fg(SELF_PROC_COLOR)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                DATA_STYLE
                            };
                            let cur_st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                st
                            } else {
                                DATA_STYLE
                            };
                            let mut r = TreeRow::info(
                                Some(row_key),
                                Some("software"),
                                pfx,
                                &glabel,
                                &human_rate(g.net_bps),
                                &human_bytes(g.net_bytes as f64),
                                st,
                            );
                            r.current_style = cur_st;
                            r.chart_key = Some(net_ck);
                            r
                        }
                        SoftwareMode::Wakeups => {
                            let is_self = g.any_alive && g.any_self;
                            let st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                Style::default()
                                    .fg(SELF_PROC_COLOR)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                WAKEUP_STYLE
                            };
                            let cur_st = if !g.any_alive {
                                DIM
                            } else if is_self {
                                st
                            } else {
                                WAKEUP_STYLE
                            };
                            let mut r = TreeRow::info(
                                Some(row_key),
                                Some("software"),
                                pfx,
                                &glabel,
                                &fmt_wakeups_rate(g.wk_ps),
                                &fmt_count(g.wk_total),
                                st,
                            );
                            r.current_style = cur_st;
                            r.chart_key = Some(wk_ck);
                            r
                        }
                    }
                    .with_children(true);
                    gr.pct = sw_pct(
                        cfg.sw_mode,
                        g.power_w,
                        g.adj_mj,
                        g.mem_bytes,
                        g.disk_bps,
                        g.disk_bytes,
                        g.net_bps,
                        g.net_bytes,
                        g.wk_ps,
                        g.wk_total,
                    );
                    gr.window_pid = g.window_pid;
                    gr.root_pid = Some(g.root_pid);
                    rows.push(gr);

                    if is_open(row_key, collapsed) {
                        let gcont = if is_last_top { "   " } else { "│  " };
                        let subnodes = build_group_hierarchy(
                            g.root_pid,
                            &g.members,
                            cfg.sw_mode,
                            cfg.proc_slice,
                            self_pid,
                        );
                        if cfg.sw_mode == SoftwareMode::Network {
                            let ep_slices: Vec<&[NetEndpoint]> = g
                                .members
                                .iter()
                                .map(|pm| pm.adj_endpoints.as_slice())
                                .collect();
                            let grp_eps = prepare_display_endpoints(
                                &ep_slices,
                                (g.net_rx_bytes, g.net_tx_bytes, g.net_rx_bps, g.net_tx_bps),
                                cfg.proc_slice,
                                cfg.quiet,
                            );
                            if grp_eps.iter().any(|ep| ep.host != OTHER_HOSTS_LABEL) {
                                emit_net_endpoint_rows(
                                    &mut TreeSink {
                                        rows: &mut rows,
                                        session,
                                        collapsed,
                                    },
                                    &grp_eps,
                                    NetEndpointEmitSpec {
                                        scope_kind: 1,
                                        id: g.root_pid,
                                        sub_id: 0,
                                        parent_key: row_key,
                                        owner_label: &glabel,
                                        cont: gcont,
                                        has_trailing_siblings: !subnodes.is_empty(),
                                        dead: !g.any_alive,
                                        root_pid: g.root_pid,
                                        sw_net_denoms: (all_sw_net as f64, m.all_procs_net_bps),
                                        owner_net: (g.net_bytes as f64, g.net_bps),
                                    },
                                );
                            }
                        }
                        let sub_ctx = SubEmitCtx {
                            root_pid: g.root_pid,
                            sw_mode: cfg.sw_mode,
                            proc_slice: cfg.proc_slice,
                            quiet: cfg.quiet,
                            self_pid,
                            cpu_tier_labels,
                            sw_pwr_denoms: (sw_mj_denom, sw_pwr_denom),
                            sw_pct_denoms: (
                                sw_mj_denom,
                                sw_pwr_denom,
                                total_ram_bytes,
                                all_sw_disk as f64,
                                m.all_procs_disk_bps,
                                all_sw_net as f64,
                                m.all_procs_net_bps,
                                all_sw_wk as f64,
                                m.all_procs_wakeups_per_sec,
                            ),
                            needle: &needle,
                        };
                        for (si, snode) in subnodes.iter().enumerate() {
                            let s_last = si + 1 == subnodes.len();
                            let spfx = format!("{gcont}{}", if s_last { "└─ " } else { "├─ " });
                            let scont = format!("{gcont}{}", if s_last { "   " } else { "│  " });
                            emit_subnode(
                                &mut TreeSink {
                                    rows: &mut rows,
                                    session,
                                    collapsed,
                                },
                                &sub_ctx,
                                snode,
                                None,
                                TreeBranch {
                                    parent: row_key,
                                    pfx: &spfx,
                                    cont: &scont,
                                },
                            );
                        }
                    }
                }
            } else {
                let mut flat: Vec<&ProcMetrics> = filtered_procs.iter().collect();
                flat.sort_by(|a, b| {
                    let (ar, at) = a.mode_pair(cfg.sw_mode);
                    let (br, bt) = b.mode_pair(cfg.sw_mode);
                    cmp_metrics(
                        ar,
                        at,
                        &a.clean_name,
                        a.p.pid,
                        br,
                        bt,
                        &b.clean_name,
                        b.p.pid,
                    )
                });
                let shown = flat.len();
                let noun = if shown == 1 { "pid" } else { "pids" };
                rows[sw_row_idx].label =
                    format!("All Processes ({shown} {noun} · by {sort_lbl}{hidden_note})");

                let proc_emit_ctx = ProcEmitCtx {
                    sw_mode: cfg.sw_mode,
                    proc_slice: cfg.proc_slice,
                    quiet: cfg.quiet,
                    self_pid,
                    cpu_tier_labels,
                    sw_pwr_denoms: (sw_mj_denom, sw_pwr_denom),
                    sw_net_denoms: (all_sw_net as f64, m.all_procs_net_bps),
                };

                for (i, pm) in flat.iter().enumerate() {
                    let is_last = i + 1 == flat.len();
                    let pct_s = sw_pct(
                        cfg.sw_mode,
                        pm.p.power_w,
                        pm.adj_mj,
                        if pm.p.alive { pm.p.phys_mem_bytes } else { 0 },
                        pm.disk_bps,
                        pm.session_dr + pm.session_dw,
                        pm.net_bps,
                        pm.session_rx + pm.session_tx,
                        pm.p.wakeups_per_sec,
                        pm.session_wk,
                    );
                    emit_single_process_row(
                        &mut TreeSink {
                            rows: &mut rows,
                            session,
                            collapsed,
                        },
                        &proc_emit_ctx,
                        pct_s,
                        pm,
                        TreeBranch {
                            parent: "software",
                            pfx: if is_last { "└─ " } else { "├─ " },
                            cont: if is_last { "   " } else { "│  " },
                        },
                    );
                }
            }
        }
    }

    for r in &mut rows {
        if let Some(ck) = r.chart_key {
            r.pinned = pinned.contains(&ck);
        }
        if let (Some(ck), Some(pfx)) = (r.chart_key.or(r.key), r.power_prefix) {
            session.prefix_by_key.insert(ck, pfx);
        }
        if let Some(parent) = r.parent {
            if let Some(key) = r.key {
                session.note_parent(key, parent);
            }
            if let Some(ck) = r.chart_key {
                session.note_parent(ck, parent);
            }
        }
    }

    (rows, forced_keep_used)
}

/// Removes the rows that sit under one of the rows `folded`: what
/// [`build_visible_rows`] produced beyond the tree in view when it was asked
/// to build the rows of pinned charts under folded parents.
pub fn drop_rows_under(rows: &mut Vec<TreeRow>, folded: &[&'static str]) {
    if folded.is_empty() {
        return;
    }
    let parent_of: HashMap<&'static str, &'static str> = rows
        .iter()
        .filter_map(|r| Some((r.key?, r.parent?)))
        .collect();
    rows.retain(|r| {
        let mut parent = r.parent;
        // The bound guards against a cycle; trees are a few levels deep.
        for _ in 0..16 {
            let Some(p) = parent else {
                return true;
            };
            if folded.contains(&p) {
                return false;
            }
            parent = parent_of.get(p).copied();
        }
        true
    });
}

#[derive(Clone, Copy, Default)]
struct SubAgg {
    power_w: f32,
    adj_mj: f64,
    mem_bytes: u64,
    mem_delta_bps: f64,
    disk_bps: f64,
    disk_bytes: u64,
    net_rx_bps: f64,
    net_tx_bps: f64,
    net_bps: f64,
    net_rx_bytes: u64,
    net_tx_bytes: u64,
    net_bytes: u64,
    wk_ps: f64,
    wk_total: u64,
    any_alive: bool,
    any_self: bool,
    any_no_sleep: bool,
    window_pid: Option<i32>,
}

impl SubAgg {
    fn from_proc(pm: &ProcMetrics<'_>, self_pid: i32) -> Self {
        let alive = pm.p.alive;
        Self {
            power_w: pm.p.power_w,
            adj_mj: pm.adj_mj,
            mem_bytes: if alive { pm.p.phys_mem_bytes } else { 0 },
            mem_delta_bps: if alive { pm.p.mem_delta_bps } else { 0.0 },
            disk_bps: pm.disk_bps,
            disk_bytes: pm.session_dr + pm.session_dw,
            net_rx_bps: pm.net_rx_bps,
            net_tx_bps: pm.net_tx_bps,
            net_bps: pm.net_bps,
            net_rx_bytes: pm.session_rx,
            net_tx_bytes: pm.session_tx,
            net_bytes: pm.session_rx + pm.session_tx,
            wk_ps: pm.p.wakeups_per_sec,
            wk_total: pm.session_wk,
            any_alive: alive,
            any_self: pm.p.pid == self_pid,
            any_no_sleep: pm.no_sleep,
            window_pid: if alive && pm.p.window_count > 0 {
                Some(pm.p.pid)
            } else {
                None
            },
        }
    }

    fn add(&mut self, o: &Self) {
        self.power_w += o.power_w;
        self.adj_mj += o.adj_mj;
        self.mem_bytes += o.mem_bytes;
        self.mem_delta_bps += o.mem_delta_bps;
        self.disk_bps += o.disk_bps;
        self.disk_bytes += o.disk_bytes;
        self.net_rx_bps += o.net_rx_bps;
        self.net_tx_bps += o.net_tx_bps;
        self.net_bps += o.net_bps;
        self.net_rx_bytes += o.net_rx_bytes;
        self.net_tx_bytes += o.net_tx_bytes;
        self.net_bytes += o.net_bytes;
        self.wk_ps += o.wk_ps;
        self.wk_total += o.wk_total;
        self.any_alive |= o.any_alive;
        self.any_self |= o.any_self;
        self.any_no_sleep |= o.any_no_sleep;
        if self.window_pid.is_none() {
            self.window_pid = o.window_pid;
        }
    }

    fn mode_pair(&self, sw_mode: SoftwareMode) -> (f64, f64) {
        match sw_mode {
            SoftwareMode::Power => (self.power_w as f64, self.adj_mj),
            SoftwareMode::Memory => (self.mem_delta_bps.abs(), self.mem_bytes as f64),
            SoftwareMode::Disk => (self.disk_bps, self.disk_bytes as f64),
            SoftwareMode::Network => (self.net_bps, self.net_bytes as f64),
            SoftwareMode::Wakeups => (self.wk_ps, self.wk_total as f64),
        }
    }

    fn inspector_line(&self) -> String {
        let lock_pfx = if self.any_no_sleep {
            "Lock: Sleep · "
        } else {
            ""
        };
        format!(
            "{lock_pfx}Mem {} ({}) · Pwr {} · Disk {} ({}) · Net {} ({}) · Wake {} ({})",
            human_bytes(self.mem_bytes as f64),
            fmt_signed_rate(self.mem_delta_bps),
            fmt_adaptive_power_est(self.power_w).trim(),
            human_rate(self.disk_bps).trim(),
            human_bytes(self.disk_bytes as f64),
            human_rate(self.net_bps).trim(),
            human_bytes(self.net_bytes as f64),
            fmt_wakeups_rate(self.wk_ps).trim(),
            fmt_count(self.wk_total)
        )
    }
}

enum SubNode<'a> {
    Proc {
        pm: &'a ProcMetrics<'a>,
        role_override: Option<&'static str>,
        children: Vec<SubNode<'a>>,
        agg: SubAgg,
        proc_count: usize,
    },
    Folder {
        sub_id: u32,
        title: String,
        strip_scope: Option<String>,
        items: Vec<SubNode<'a>>,
        agg: SubAgg,
        proc_count: usize,
    },
}

impl<'a> SubNode<'a> {
    fn agg(&self) -> &SubAgg {
        match self {
            Self::Proc { agg, .. } | Self::Folder { agg, .. } => agg,
        }
    }

    fn sort_id(&self) -> i32 {
        match self {
            Self::Proc { pm, .. } => pm.p.pid,
            Self::Folder { sub_id, .. } => (*sub_id & 0x7fff_ffff) as i32,
        }
    }

    fn sort_name(&self) -> &str {
        match self {
            Self::Proc { pm, .. } => pm.clean_name.as_str(),
            Self::Folder { title, .. } => title.as_str(),
        }
    }

    fn first_match_hint(&self, needle: &str) -> Option<&str> {
        match self {
            Self::Proc { pm, children, .. } => {
                if pm.clean_name.to_lowercase().contains(needle) {
                    return Some(pm.clean_name.as_str());
                }
                if pm.detail_tag.to_lowercase().contains(needle) {
                    return Some(pm.detail_tag.as_str());
                }
                if let Some(ep) = pm
                    .adj_endpoints
                    .iter()
                    .find(|ep| ep.host.to_lowercase().contains(needle))
                {
                    return Some(ep.host.as_str());
                }
                children.iter().find_map(|c| c.first_match_hint(needle))
            }
            Self::Folder { items, .. } => items.iter().find_map(|c| c.first_match_hint(needle)),
        }
    }

    fn collect_endpoints<'b>(&'b self, out: &mut Vec<&'b [NetEndpoint]>) {
        match self {
            Self::Proc { pm, children, .. } => {
                if !pm.adj_endpoints.is_empty() {
                    out.push(pm.adj_endpoints.as_slice());
                }
                for c in children {
                    c.collect_endpoints(out);
                }
            }
            Self::Folder { items, .. } => {
                for it in items {
                    it.collect_endpoints(out);
                }
            }
        }
    }
}

/// The id of a sub-folder within its app: a hash of what kind of folder it
/// is (`tag`), its name, its depth and `parent`, which identifies the row it
/// sits under (0 at the top of the app, the id of the folder above, or the
/// pid of the process above).
///
/// The id selects the folder's row key, and with it its fold state, its
/// charts and where the cursor finds it again. Without the parent, folders
/// of the same name under different parents (a `node` folder in each of two
/// workspaces) were one row to all of that: they folded together and pulled
/// the cursor from one to the other.
fn fnv_sub_id(tag: &str, name: &str, depth: usize, parent: u32) -> u32 {
    let mut h: u32 = 0x811c_9dc5 ^ (depth as u32);
    for b in parent
        .to_le_bytes()
        .into_iter()
        .chain(tag.bytes())
        .chain(name.bytes())
    {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    (h & 0x7fff_ffff).max(1)
}

fn cmp_names_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
        .then_with(|| a.cmp(b))
}

fn cmp_subnodes(
    a: &SubNode<'_>,
    b: &SubNode<'_>,
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
) -> std::cmp::Ordering {
    let aa = a.agg();
    let ba = b.agg();
    let (ar, at) = aa.mode_pair(sw_mode);
    let (br, bt) = ba.mode_pair(sw_mode);
    match proc_slice {
        ProcessSlice::Power => br
            .total_cmp(&ar)
            .then_with(|| bt.total_cmp(&at))
            .then_with(|| a.sort_id().cmp(&b.sort_id())),
        ProcessSlice::Cumulative => bt
            .total_cmp(&at)
            .then_with(|| br.total_cmp(&ar))
            .then_with(|| a.sort_id().cmp(&b.sort_id())),
        ProcessSlice::Name => cmp_names_ci(a.sort_name(), b.sort_name())
            .then_with(|| bt.total_cmp(&at))
            .then_with(|| a.sort_id().cmp(&b.sort_id())),
    }
}

fn primary_scope_of(node: &SubNode<'_>) -> Option<String> {
    let SubNode::Proc { pm, .. } = node else {
        return None;
    };
    let seg = pm.detail_tag.split(" · ").next()?.trim();
    if seg.is_empty() || is_generic_helper_context(seg) {
        return None;
    }
    Some(seg.to_string())
}

/// Groups leaf processes of the same name into role folders. `parent`
/// identifies the row the nodes sit under (see [`fnv_sub_id`]).
fn cluster_leaf_buckets<'a>(
    nodes: Vec<SubNode<'a>>,
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    depth: usize,
    parent: u32,
) -> Vec<SubNode<'a>> {
    if nodes.len() < 3 || depth > 5 {
        let mut v = nodes;
        v.sort_by(|a, b| cmp_subnodes(a, b, sw_mode, proc_slice));
        return v;
    }
    let mut leaf_counts: HashMap<String, usize> = HashMap::new();
    for n in &nodes {
        if let SubNode::Proc { pm, children, .. } = n {
            if children.is_empty() {
                *leaf_counts.entry(pm.clean_name.clone()).or_insert(0) += 1;
            }
        }
    }
    let mut buckets: HashMap<String, Vec<SubNode<'a>>> = HashMap::new();
    let mut out: Vec<SubNode<'a>> = Vec::with_capacity(nodes.len());
    for n in nodes {
        let bucket_name = match &n {
            SubNode::Proc { pm, children, .. }
                if children.is_empty()
                    && leaf_counts.get(&pm.clean_name).copied().unwrap_or(0) >= 2 =>
            {
                Some(pm.clean_name.clone())
            }
            _ => None,
        };
        if let Some(bname) = bucket_name {
            buckets.entry(bname).or_default().push(n);
        } else {
            out.push(n);
        }
    }
    for (bname, mut items) in buckets {
        items.sort_by(|a, b| cmp_subnodes(a, b, sw_mode, proc_slice));
        let mut agg = SubAgg::default();
        let mut proc_count = 0usize;
        for it in &items {
            agg.add(it.agg());
            proc_count += match it {
                SubNode::Proc { proc_count: c, .. } | SubNode::Folder { proc_count: c, .. } => *c,
            };
        }
        out.push(SubNode::Folder {
            sub_id: fnv_sub_id("role:", &bname, depth, parent),
            title: bname,
            strip_scope: None,
            items,
            agg,
            proc_count,
        });
    }
    out.sort_by(|a, b| cmp_subnodes(a, b, sw_mode, proc_slice));
    out
}

/// Groups the nodes under one row into scope and role folders. `parent`
/// identifies that row (see [`fnv_sub_id`]).
fn cluster_subnodes<'a>(
    nodes: Vec<SubNode<'a>>,
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    depth: usize,
    allow_scopes: bool,
    parent: u32,
) -> Vec<SubNode<'a>> {
    if nodes.len() < 3 || depth > 5 {
        let mut v = nodes;
        v.sort_by(|a, b| cmp_subnodes(a, b, sw_mode, proc_slice));
        return v;
    }
    if !allow_scopes {
        return cluster_leaf_buckets(nodes, sw_mode, proc_slice, depth, parent);
    }

    let mut scope_counts: HashMap<String, (usize, String)> = HashMap::new();
    for n in &nodes {
        if let Some(sc) = primary_scope_of(n) {
            let entry = scope_counts
                .entry(sc.to_lowercase())
                .or_insert_with(|| (0, sc));
            entry.0 += 1;
        }
    }

    let mut scope_groups: HashMap<String, Vec<SubNode<'a>>> = HashMap::new();
    let mut remaining: Vec<SubNode<'a>> = Vec::with_capacity(nodes.len());
    for n in nodes {
        if let Some(sc) = primary_scope_of(&n) {
            let low = sc.to_lowercase();
            if scope_counts.get(&low).map(|(c, _)| *c).unwrap_or(0) >= 2 {
                scope_groups.entry(low).or_default().push(n);
                continue;
            }
        }
        remaining.push(n);
    }

    let mut out = cluster_leaf_buckets(remaining, sw_mode, proc_slice, depth, parent);
    for (low, raw_items) in scope_groups {
        let display = scope_counts
            .remove(&low)
            .map(|(_, d)| d)
            .unwrap_or_else(|| low.clone());
        let scope_id = fnv_sub_id("scope:", &low, depth, parent);
        let items = cluster_leaf_buckets(raw_items, sw_mode, proc_slice, depth + 1, scope_id);
        let mut agg = SubAgg::default();
        let mut proc_count = 0usize;
        for it in &items {
            agg.add(it.agg());
            proc_count += match it {
                SubNode::Proc { proc_count: c, .. } | SubNode::Folder { proc_count: c, .. } => *c,
            };
        }
        out.push(SubNode::Folder {
            sub_id: scope_id,
            title: display.clone(),
            strip_scope: Some(display),
            items,
            agg,
            proc_count,
        });
    }
    out.sort_by(|a, b| cmp_subnodes(a, b, sw_mode, proc_slice));
    out
}

fn build_group_hierarchy<'a>(
    root_pid: i32,
    members: &[&'a ProcMetrics<'a>],
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    self_pid: i32,
) -> Vec<SubNode<'a>> {
    let mut main_pm: Option<&'a ProcMetrics<'a>> = None;
    let mut rest: Vec<&'a ProcMetrics<'a>> = Vec::with_capacity(members.len());
    for &m_it in members {
        if root_pid > 0 && m_it.p.pid == root_pid && main_pm.is_none() {
            main_pm = Some(m_it);
        } else {
            rest.push(m_it);
        }
    }

    let idx_by_pid: HashMap<i32, usize> = rest
        .iter()
        .enumerate()
        .map(|(i, pm)| (pm.p.pid, i))
        .collect();
    let mut kids_of: Vec<Vec<usize>> = vec![Vec::new(); rest.len()];
    let mut roots: Vec<usize> = Vec::new();

    for (idx, pm) in rest.iter().enumerate() {
        let pp = pm.p.ppid;
        let valid_parent = if pp > 1 && pp != root_pid && pp != pm.p.pid {
            idx_by_pid.get(&pp).copied().filter(|&pidx| {
                // Guard against pathological ppid cycles.
                let mut cur = pidx;
                let mut steps = 0usize;
                let mut ok = true;
                while steps < 16 {
                    if cur == idx {
                        ok = false;
                        break;
                    }
                    let next_pp = rest[cur].p.ppid;
                    let Some(&np) = idx_by_pid.get(&next_pp) else {
                        break;
                    };
                    if np == cur {
                        break;
                    }
                    cur = np;
                    steps += 1;
                }
                ok
            })
        } else {
            None
        };
        if let Some(pidx) = valid_parent {
            kids_of[pidx].push(idx);
        } else {
            roots.push(idx);
        }
    }

    fn build_proc_node<'a>(
        idx: usize,
        rest: &[&'a ProcMetrics<'a>],
        kids_of: &[Vec<usize>],
        sw_mode: SoftwareMode,
        proc_slice: ProcessSlice,
        self_pid: i32,
        depth: usize,
    ) -> SubNode<'a> {
        let pm = rest[idx];
        let mut agg = SubAgg::from_proc(pm, self_pid);
        let mut proc_count = 1usize;
        let children = if depth < 6 && !kids_of[idx].is_empty() {
            let raw_kids: Vec<SubNode<'a>> = kids_of[idx]
                .iter()
                .map(|&ci| {
                    build_proc_node(ci, rest, kids_of, sw_mode, proc_slice, self_pid, depth + 1)
                })
                .collect();
            for k in &raw_kids {
                agg.add(k.agg());
                proc_count += match k {
                    SubNode::Proc { proc_count: c, .. } | SubNode::Folder { proc_count: c, .. } => {
                        *c
                    }
                };
            }
            // The folders among a process's children are told apart from
            // those of its siblings by its pid.
            cluster_subnodes(
                raw_kids,
                sw_mode,
                proc_slice,
                depth + 1,
                false,
                pm.p.pid as u32,
            )
        } else {
            Vec::new()
        };
        SubNode::Proc {
            pm,
            role_override: None,
            children,
            agg,
            proc_count,
        }
    }

    let raw_top: Vec<SubNode<'a>> = roots
        .into_iter()
        .map(|i| build_proc_node(i, &rest, &kids_of, sw_mode, proc_slice, self_pid, 0))
        .collect();
    let mut top = cluster_subnodes(raw_top, sw_mode, proc_slice, 0, true, 0);
    if let Some(m_pm) = main_pm {
        top.push(SubNode::Proc {
            pm: m_pm,
            role_override: Some("main"),
            children: Vec::new(),
            agg: SubAgg::from_proc(m_pm, self_pid),
            proc_count: 1,
        });
        top.sort_by(|a, b| cmp_subnodes(a, b, sw_mode, proc_slice));
    }
    top
}

struct SubEmitCtx<'a> {
    root_pid: i32,
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    quiet: bool,
    self_pid: i32,
    cpu_tier_labels: (&'a str, &'a str),
    sw_pwr_denoms: (f64, f64),
    sw_pct_denoms: (f64, f64, f64, f64, f64, f64, f64, f64, f64),
    needle: &'a str,
}

impl<'a> SubEmitCtx<'a> {
    fn proc_ctx(&self) -> ProcEmitCtx<'a> {
        let (_, _, _, _, _, all_sw_net, net_bps_denom, _, _) = self.sw_pct_denoms;
        ProcEmitCtx {
            sw_mode: self.sw_mode,
            proc_slice: self.proc_slice,
            quiet: self.quiet,
            self_pid: self.self_pid,
            cpu_tier_labels: self.cpu_tier_labels,
            sw_pwr_denoms: self.sw_pwr_denoms,
            sw_net_denoms: (all_sw_net, net_bps_denom),
        }
    }
}

impl SubEmitCtx<'_> {
    fn pct_of(&self, agg: &SubAgg) -> String {
        let (
            sw_mj_denom,
            sw_pwr_denom,
            total_ram_bytes,
            all_sw_disk,
            disk_bps_denom,
            all_sw_net,
            net_bps_denom,
            all_sw_wk,
            wk_ps_denom,
        ) = self.sw_pct_denoms;
        match self.sw_mode {
            SoftwareMode::Power => {
                if sw_mj_denom > 1e-3 && agg.adj_mj > 0.0 {
                    fmt_pct((agg.adj_mj / sw_mj_denom * 100.0) as f32)
                } else if sw_mj_denom <= 1e-3 && sw_pwr_denom > 1e-6 && agg.power_w > 0.0 {
                    fmt_pct((agg.power_w as f64 / sw_pwr_denom * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Memory => {
                if total_ram_bytes > 0.0 && agg.mem_bytes > 0 {
                    fmt_pct((agg.mem_bytes as f64 / total_ram_bytes * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Disk => {
                if all_sw_disk > 0.0 && agg.disk_bytes > 0 {
                    fmt_pct((agg.disk_bytes as f64 / all_sw_disk * 100.0) as f32)
                } else if all_sw_disk == 0.0 && disk_bps_denom > 1.0 && agg.disk_bps > 0.0 {
                    fmt_pct((agg.disk_bps / disk_bps_denom * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Network => {
                if all_sw_net > 0.0 && agg.net_bytes > 0 {
                    fmt_pct((agg.net_bytes as f64 / all_sw_net * 100.0) as f32)
                } else if all_sw_net == 0.0 && net_bps_denom > 1.0 && agg.net_bps > 0.0 {
                    fmt_pct((agg.net_bps / net_bps_denom * 100.0) as f32)
                } else {
                    String::new()
                }
            }
            SoftwareMode::Wakeups => {
                if all_sw_wk > 0.0 && agg.wk_total > 0 {
                    fmt_pct((agg.wk_total as f64 / all_sw_wk * 100.0) as f32)
                } else if all_sw_wk == 0.0 && wk_ps_denom > 0.1 && agg.wk_ps > 0.0 {
                    fmt_pct((agg.wk_ps / wk_ps_denom * 100.0) as f32)
                } else {
                    String::new()
                }
            }
        }
    }
}

fn trim_scope_prefix<'a>(detail: &'a str, strip_scope: Option<&str>) -> &'a str {
    if let Some(sc) = strip_scope {
        if detail.eq_ignore_ascii_case(sc) {
            return "";
        }
        if detail.len() > sc.len() + 3
            && detail[..sc.len()].eq_ignore_ascii_case(sc)
            && detail[sc.len()..].starts_with(" · ")
        {
            return detail[sc.len() + 3..].trim();
        }
    }
    detail
}

struct TreeSink<'a> {
    rows: &'a mut Vec<TreeRow>,
    session: &'a mut SessionState,
    collapsed: &'a mut HashSet<&'static str>,
}

#[derive(Clone, Copy)]
struct TreeBranch<'a> {
    parent: &'static str,
    pfx: &'a str,
    cont: &'a str,
}

fn emit_sub_aggregate_row(
    sink: &mut TreeSink<'_>,
    ctx: &SubEmitCtx<'_>,
    sub_id: u32,
    label: &str,
    agg: &SubAgg,
    parent_key: &'static str,
    pfx: &str,
) -> &'static str {
    let session = &mut *sink.session;
    let collapsed = &mut *sink.collapsed;
    let rows = &mut *sink.rows;
    let row_key = session.sub_group_key(ctx.root_pid, sub_id, 0);
    if !session.labels.contains_key(row_key) {
        collapsed.insert(row_key);
    }
    let pwr_ck = session.sub_group_key(ctx.root_pid, sub_id, 1);
    let dsk_ck = session.sub_group_key(ctx.root_pid, sub_id, 2);
    let net_ck = session.sub_group_key(ctx.root_pid, sub_id, 3);
    let wk_ck = session.sub_group_key(ctx.root_pid, sub_id, 4);
    let mem_ck = session.sub_group_key(ctx.root_pid, sub_id, 5);

    session.record_sub_once_per_tick(pwr_ck, agg.power_w as f64);
    session.record_sub_once_per_tick(mem_ck, agg.mem_bytes as f64);
    session.record_sub_once_per_tick(dsk_ck, agg.disk_bps);
    session.record_sub_once_per_tick(net_ck, agg.net_bps);
    session.record_sub_once_per_tick(wk_ck, agg.wk_ps);

    session.current_by_key.insert(pwr_ck, agg.power_w as f64);
    session.current_by_key.insert(mem_ck, agg.mem_bytes as f64);
    session.current_by_key.insert(dsk_ck, agg.disk_bps);
    session.current_by_key.insert(net_ck, agg.net_bps);
    session.current_by_key.insert(wk_ck, agg.wk_ps);

    session.labels.insert(pwr_ck, label.to_string());
    session.labels.insert(mem_ck, format!("{label} [Memory]"));
    session.labels.insert(dsk_ck, format!("{label} [Disk]"));
    session.labels.insert(net_ck, format!("{label} [Net]"));
    session.labels.insert(wk_ck, format!("{label} [Wakeups]"));

    let insp = agg.inspector_line();
    for ck in [row_key, pwr_ck, mem_ck, dsk_ck, net_ck, wk_ck] {
        session.inspector_by_key.insert(ck, insp.clone());
    }

    let mut r = match ctx.sw_mode {
        SoftwareMode::Power => {
            let color = if !agg.any_alive {
                Color::DarkGray
            } else if agg.any_self {
                SELF_PROC_COLOR
            } else {
                power_color(agg.power_w)
            };
            let mut row = TreeRow::pw_est(
                row_key,
                Some(parent_key),
                pfx,
                label,
                agg.power_w,
                agg.adj_mj / 3600.0 / 1000.0,
                Style::default().fg(color),
            );
            row.wh_for_pct = None;
            row.chart_key = Some(pwr_ck);
            row.current = fmt_adaptive_power_est(agg.power_w);
            row.current_style = Style::default().fg(color);
            row
        }
        SoftwareMode::Memory => {
            let st = if !agg.any_alive {
                DIM
            } else if agg.any_self {
                Style::default().fg(SELF_PROC_COLOR)
            } else {
                MEM_STYLE
            };
            let cur_st = if !agg.any_alive { DIM } else { MEM_STYLE };
            let mut row = TreeRow::info(
                Some(row_key),
                Some(parent_key),
                pfx,
                label,
                &fmt_signed_rate(agg.mem_delta_bps),
                &human_bytes(agg.mem_bytes as f64),
                st,
            );
            row.current_style = cur_st;
            row.chart_key = Some(mem_ck);
            row
        }
        SoftwareMode::Disk => {
            let st = if !agg.any_alive {
                DIM
            } else if agg.any_self {
                Style::default().fg(SELF_PROC_COLOR)
            } else {
                DATA_STYLE
            };
            let cur_st = if !agg.any_alive { DIM } else { DATA_STYLE };
            let mut row = TreeRow::info(
                Some(row_key),
                Some(parent_key),
                pfx,
                label,
                &human_rate(agg.disk_bps),
                &human_bytes(agg.disk_bytes as f64),
                st,
            );
            row.current_style = cur_st;
            row.chart_key = Some(dsk_ck);
            row
        }
        SoftwareMode::Network => {
            let st = if !agg.any_alive {
                DIM
            } else if agg.any_self {
                Style::default().fg(SELF_PROC_COLOR)
            } else {
                DATA_STYLE
            };
            let cur_st = if !agg.any_alive { DIM } else { DATA_STYLE };
            let mut row = TreeRow::info(
                Some(row_key),
                Some(parent_key),
                pfx,
                label,
                &human_rate(agg.net_bps),
                &human_bytes(agg.net_bytes as f64),
                st,
            );
            row.current_style = cur_st;
            row.chart_key = Some(net_ck);
            row
        }
        SoftwareMode::Wakeups => {
            let st = if !agg.any_alive {
                DIM
            } else if agg.any_self {
                Style::default().fg(SELF_PROC_COLOR)
            } else {
                WAKEUP_STYLE
            };
            let cur_st = if !agg.any_alive { DIM } else { WAKEUP_STYLE };
            let mut row = TreeRow::info(
                Some(row_key),
                Some(parent_key),
                pfx,
                label,
                &fmt_wakeups_rate(agg.wk_ps),
                &fmt_count(agg.wk_total),
                st,
            );
            row.current_style = cur_st;
            row.chart_key = Some(wk_ck);
            row
        }
    }
    .with_children(true);
    r.pct = ctx.pct_of(agg);
    r.window_pid = agg.window_pid;
    r.root_pid = Some(ctx.root_pid);
    rows.push(r);
    row_key
}

fn emit_subnode(
    sink: &mut TreeSink<'_>,
    ctx: &SubEmitCtx<'_>,
    node: &SubNode<'_>,
    strip_scope: Option<&str>,
    branch: TreeBranch<'_>,
) {
    let parent_key = branch.parent;
    let pfx = branch.pfx;
    let cont = branch.cont;
    match node {
        SubNode::Proc {
            pm,
            role_override,
            children,
            agg,
            proc_count,
        } => {
            let pctx = ctx.proc_ctx();
            if children.is_empty() {
                let pct = ctx.pct_of(agg);
                emit_single_process_row_ext(
                    sink,
                    &pctx,
                    pct,
                    pm,
                    strip_scope,
                    *role_override,
                    branch,
                );
            } else {
                let sub_id = (pm.p.pid as u32) ^ 0x8000_0000;
                let trimmed = trim_scope_prefix(&pm.detail_tag, strip_scope);
                let ctx_part = if !trimmed.is_empty() {
                    format!(" · {trimmed}")
                } else {
                    String::new()
                };
                let sleep_tag = if agg.any_no_sleep { " [no-sleep]" } else { "" };
                let dead_tag = if !agg.any_alive { " [dead]" } else { "" };
                let label = format!(
                    "{}{} (pid {}, {} procs){}{}",
                    pm.clean_name, ctx_part, pm.p.pid, proc_count, sleep_tag, dead_tag
                );
                let sub_row_key =
                    emit_sub_aggregate_row(sink, ctx, sub_id, &label, agg, parent_key, pfx);
                if !sink.collapsed.contains(sub_row_key) {
                    if ctx.sw_mode == SoftwareMode::Network {
                        let mut ep_slices = Vec::new();
                        node.collect_endpoints(&mut ep_slices);
                        let sub_eps = prepare_display_endpoints(
                            &ep_slices,
                            (
                                agg.net_rx_bytes,
                                agg.net_tx_bytes,
                                agg.net_rx_bps,
                                agg.net_tx_bps,
                            ),
                            ctx.proc_slice,
                            ctx.quiet,
                        );
                        if sub_eps.iter().any(|ep| ep.host != OTHER_HOSTS_LABEL) {
                            emit_net_endpoint_rows(
                                sink,
                                &sub_eps,
                                NetEndpointEmitSpec {
                                    scope_kind: 2,
                                    id: ctx.root_pid,
                                    sub_id,
                                    parent_key: sub_row_key,
                                    owner_label: &label,
                                    cont,
                                    has_trailing_siblings: true,
                                    dead: !agg.any_alive,
                                    root_pid: ctx.root_pid,
                                    sw_net_denoms: pctx.sw_net_denoms,
                                    owner_net: (agg.net_bytes as f64, agg.net_bps),
                                },
                            );
                        }
                    }
                    let self_agg = SubAgg::from_proc(pm, ctx.self_pid);
                    let self_pct = ctx.pct_of(&self_agg);
                    let self_pfx = format!("{cont}├─ ");
                    let self_cont = format!("{cont}│  ");
                    emit_single_process_row_ext(
                        sink,
                        &pctx,
                        self_pct,
                        pm,
                        strip_scope,
                        Some("self"),
                        TreeBranch {
                            parent: sub_row_key,
                            pfx: &self_pfx,
                            cont: &self_cont,
                        },
                    );
                    for (ci, child) in children.iter().enumerate() {
                        let c_last = ci + 1 == children.len();
                        let cpfx = format!("{cont}{}", if c_last { "└─ " } else { "├─ " });
                        let ccont = format!("{cont}{}", if c_last { "   " } else { "│  " });
                        emit_subnode(
                            sink,
                            ctx,
                            child,
                            None,
                            TreeBranch {
                                parent: sub_row_key,
                                pfx: &cpfx,
                                cont: &ccont,
                            },
                        );
                    }
                }
            }
        }
        SubNode::Folder {
            sub_id,
            title,
            strip_scope: folder_scope,
            items,
            agg,
            proc_count,
        } => {
            let sleep_tag = if agg.any_no_sleep { " [no-sleep]" } else { "" };
            let dead_tag = if !agg.any_alive { " [dead]" } else { "" };
            let mut match_suffix = String::new();
            if !ctx.needle.is_empty() && !title.to_lowercase().contains(ctx.needle) {
                if let Some(hit) = node.first_match_hint(ctx.needle) {
                    match_suffix = format!(" · {hit}");
                }
            }
            let label = format!(
                "{}{} ({} procs){}{}",
                title, match_suffix, proc_count, sleep_tag, dead_tag
            );
            let sub_row_key =
                emit_sub_aggregate_row(sink, ctx, *sub_id, &label, agg, parent_key, pfx);
            if !sink.collapsed.contains(sub_row_key) {
                if ctx.sw_mode == SoftwareMode::Network {
                    let mut ep_slices = Vec::new();
                    node.collect_endpoints(&mut ep_slices);
                    let sub_eps = prepare_display_endpoints(
                        &ep_slices,
                        (
                            agg.net_rx_bytes,
                            agg.net_tx_bytes,
                            agg.net_rx_bps,
                            agg.net_tx_bps,
                        ),
                        ctx.proc_slice,
                        ctx.quiet,
                    );
                    if sub_eps.iter().any(|ep| ep.host != OTHER_HOSTS_LABEL) {
                        let pctx = ctx.proc_ctx();
                        emit_net_endpoint_rows(
                            sink,
                            &sub_eps,
                            NetEndpointEmitSpec {
                                scope_kind: 2,
                                id: ctx.root_pid,
                                sub_id: *sub_id,
                                parent_key: sub_row_key,
                                owner_label: &label,
                                cont,
                                has_trailing_siblings: !items.is_empty(),
                                dead: !agg.any_alive,
                                root_pid: ctx.root_pid,
                                sw_net_denoms: pctx.sw_net_denoms,
                                owner_net: (agg.net_bytes as f64, agg.net_bps),
                            },
                        );
                    }
                }
                let child_strip = folder_scope.as_deref().or(strip_scope);
                for (ii, item) in items.iter().enumerate() {
                    let i_last = ii + 1 == items.len();
                    let ipfx = format!("{cont}{}", if i_last { "└─ " } else { "├─ " });
                    let icont = format!("{cont}{}", if i_last { "   " } else { "│  " });
                    emit_subnode(
                        sink,
                        ctx,
                        item,
                        child_strip,
                        TreeBranch {
                            parent: sub_row_key,
                            pfx: &ipfx,
                            cont: &icont,
                        },
                    );
                }
            }
        }
    }
}

struct ProcEmitCtx<'a> {
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    quiet: bool,
    self_pid: i32,
    cpu_tier_labels: (&'a str, &'a str),
    sw_pwr_denoms: (f64, f64),
    sw_net_denoms: (f64, f64),
}

const MAX_DISPLAY_ENDPOINTS: usize = 10;

fn prepare_display_endpoints(
    sources: &[&[NetEndpoint]],
    owner_rx_tx: (u64, u64, f64, f64),
    proc_slice: ProcessSlice,
    quiet: bool,
) -> Vec<NetEndpoint> {
    let mut by_host: HashMap<String, NetEndpoint> = HashMap::new();
    let mut sum_in_rx = 0u64;
    let mut sum_in_tx = 0u64;
    let mut sum_in_rx_bps = 0.0f64;
    let mut sum_in_tx_bps = 0.0f64;

    for &slice in sources {
        for ep in slice {
            sum_in_rx = sum_in_rx.saturating_add(ep.session_rx_bytes);
            sum_in_tx = sum_in_tx.saturating_add(ep.session_tx_bytes);
            sum_in_rx_bps += ep.rx_bps;
            sum_in_tx_bps += ep.tx_bps;
            let clean = strip_control_chars(&ep.host);
            let entry = by_host.entry(clean.clone()).or_insert_with(|| NetEndpoint {
                host: clean,
                ..Default::default()
            });
            entry.rx_bps += ep.rx_bps;
            entry.tx_bps += ep.tx_bps;
            entry.session_rx_bytes = entry.session_rx_bytes.saturating_add(ep.session_rx_bytes);
            entry.session_tx_bytes = entry.session_tx_bytes.saturating_add(ep.session_tx_bytes);
        }
    }

    let (owner_rx, owner_tx, owner_rx_bps, owner_tx_bps) = owner_rx_tx;
    let rem_rx = owner_rx.saturating_sub(sum_in_rx);
    let rem_tx = owner_tx.saturating_sub(sum_in_tx);
    let raw_rem_rx_bps = (owner_rx_bps - sum_in_rx_bps).max(0.0);
    let raw_rem_tx_bps = (owner_tx_bps - sum_in_tx_bps).max(0.0);
    let rem_rx_bps = if raw_rem_rx_bps >= 1.0 {
        raw_rem_rx_bps
    } else {
        0.0
    };
    let rem_tx_bps = if raw_rem_tx_bps >= 1.0 {
        raw_rem_tx_bps
    } else {
        0.0
    };

    let mut other = by_host
        .remove(OTHER_HOSTS_LABEL)
        .unwrap_or_else(|| NetEndpoint {
            host: OTHER_HOSTS_LABEL.to_string(),
            ..Default::default()
        });
    other.rx_bps += rem_rx_bps;
    other.tx_bps += rem_tx_bps;
    other.session_rx_bytes = other.session_rx_bytes.saturating_add(rem_rx);
    other.session_tx_bytes = other.session_tx_bytes.saturating_add(rem_tx);

    let mut named: Vec<NetEndpoint> = by_host
        .into_values()
        .filter(|ep| {
            let rate = ep.rx_bps + ep.tx_bps;
            let tot = ep.session_rx_bytes.saturating_add(ep.session_tx_bytes);
            (!quiet || rate > 0.001) && (tot > 0 || rate > 0.0)
        })
        .collect();

    let cmp_ep_traffic = |a: &NetEndpoint, b: &NetEndpoint| {
        let ar = a.rx_bps + a.tx_bps;
        let br = b.rx_bps + b.tx_bps;
        let at = a.session_rx_bytes.saturating_add(a.session_tx_bytes);
        let bt = b.session_rx_bytes.saturating_add(b.session_tx_bytes);
        match proc_slice {
            ProcessSlice::Power => br
                .total_cmp(&ar)
                .then_with(|| bt.cmp(&at))
                .then_with(|| cmp_names_ci(&a.host, &b.host)),
            ProcessSlice::Cumulative | ProcessSlice::Name => bt
                .cmp(&at)
                .then_with(|| br.total_cmp(&ar))
                .then_with(|| cmp_names_ci(&a.host, &b.host)),
        }
    };
    named.sort_by(cmp_ep_traffic);

    let other_has_any = other.session_rx_bytes > 0
        || other.session_tx_bytes > 0
        || other.rx_bps + other.tx_bps > 0.0;
    if named.len() + usize::from(other_has_any) > MAX_DISPLAY_ENDPOINTS {
        let keep = MAX_DISPLAY_ENDPOINTS - 1;
        for t in named.split_off(keep) {
            other.rx_bps += t.rx_bps;
            other.tx_bps += t.tx_bps;
            other.session_rx_bytes = other.session_rx_bytes.saturating_add(t.session_rx_bytes);
            other.session_tx_bytes = other.session_tx_bytes.saturating_add(t.session_tx_bytes);
        }
    }
    if proc_slice == ProcessSlice::Name {
        named.sort_by(|a, b| cmp_names_ci(&a.host, &b.host));
    }

    let other_rate = other.rx_bps + other.tx_bps;
    let other_tot = other
        .session_rx_bytes
        .saturating_add(other.session_tx_bytes);
    if (!quiet || other_rate > 0.001) && (other_tot > 0 || other_rate > 0.0) {
        named.push(other);
    }
    named
}

struct NetEndpointEmitSpec<'a> {
    scope_kind: u8,
    id: i32,
    sub_id: u32,
    parent_key: &'static str,
    owner_label: &'a str,
    cont: &'a str,
    has_trailing_siblings: bool,
    dead: bool,
    root_pid: i32,
    sw_net_denoms: (f64, f64),
    owner_net: (f64, f64),
}

fn emit_net_endpoint_rows(
    sink: &mut TreeSink<'_>,
    endpoints: &[NetEndpoint],
    spec: NetEndpointEmitSpec<'_>,
) {
    let rows = &mut *sink.rows;
    let session = &mut *sink.session;
    let collapsed = &mut *sink.collapsed;
    let (all_sw_net, sw_net_bps) = spec.sw_net_denoms;
    let (owner_tot, owner_bps) = spec.owner_net;
    let tot_denom = if all_sw_net > 0.0 {
        all_sw_net
    } else {
        owner_tot
    };
    let bps_denom = if sw_net_bps > 1.0 {
        sw_net_bps
    } else {
        owner_bps
    };
    let pct_for = |bytes: u64, bps: f64| -> String {
        if tot_denom > 0.0 && bytes > 0 {
            fmt_pct((bytes as f64 / tot_denom * 100.0) as f32)
        } else if tot_denom == 0.0 && bps_denom > 0.0 && bps > 0.0 {
            fmt_pct((bps / bps_denom * 100.0) as f32)
        } else {
            String::new()
        }
    };
    let st = if spec.dead { DIM } else { DATA_STYLE };

    for (idx, ep) in endpoints.iter().enumerate() {
        let clean_host = strip_control_chars(&ep.host);
        let ep_row_key = session.net_endpoint_part_key(
            spec.scope_kind,
            0,
            spec.id,
            spec.sub_id,
            idx,
            &clean_host,
        );
        let ep_tot_ck = session.net_endpoint_part_key(
            spec.scope_kind,
            1,
            spec.id,
            spec.sub_id,
            idx,
            &clean_host,
        );
        let ep_rx_rkey = session.net_endpoint_part_key(
            spec.scope_kind,
            2,
            spec.id,
            spec.sub_id,
            idx,
            &clean_host,
        );
        let ep_rx_ck = session.net_endpoint_part_key(
            spec.scope_kind,
            3,
            spec.id,
            spec.sub_id,
            idx,
            &clean_host,
        );
        let ep_tx_rkey = session.net_endpoint_part_key(
            spec.scope_kind,
            4,
            spec.id,
            spec.sub_id,
            idx,
            &clean_host,
        );
        let ep_tx_ck = session.net_endpoint_part_key(
            spec.scope_kind,
            5,
            spec.id,
            spec.sub_id,
            idx,
            &clean_host,
        );

        if session.collapsed_seeded.insert(ep_row_key) {
            collapsed.insert(ep_row_key);
        }

        let ep_rate = ep.rx_bps + ep.tx_bps;
        let ep_tot = ep.session_rx_bytes.saturating_add(ep.session_tx_bytes);
        session.record_sub_once_per_tick(ep_tot_ck, ep_rate);
        session.record_sub_once_per_tick(ep_rx_ck, ep.rx_bps);
        session.record_sub_once_per_tick(ep_tx_ck, ep.tx_bps);
        session.current_by_key.insert(ep_tot_ck, ep_rate);
        session.current_by_key.insert(ep_rx_ck, ep.rx_bps);
        session.current_by_key.insert(ep_tx_ck, ep.tx_bps);

        let row_label = format!("⇄ {clean_host}");
        session
            .labels
            .insert(ep_tot_ck, format!("{} [{row_label}]", spec.owner_label));
        session.labels.insert(
            ep_rx_ck,
            format!("{} [{row_label} ↓ Download]", spec.owner_label),
        );
        session.labels.insert(
            ep_tx_ck,
            format!("{} [{row_label} ↑ Upload]", spec.owner_label),
        );

        let insp = format!(
            "↓ {} ({}) · ↑ {} ({})",
            human_rate(ep.rx_bps).trim(),
            human_bytes(ep.session_rx_bytes as f64),
            human_rate(ep.tx_bps).trim(),
            human_bytes(ep.session_tx_bytes as f64),
        );
        for ck in [
            ep_row_key, ep_tot_ck, ep_rx_rkey, ep_rx_ck, ep_tx_rkey, ep_tx_ck,
        ] {
            session.inspector_by_key.insert(ck, insp.clone());
        }

        let is_last = !spec.has_trailing_siblings && idx + 1 == endpoints.len();
        let pfx = format!("{}{}", spec.cont, if is_last { "└─ " } else { "├─ " });
        let mut r = TreeRow::info(
            Some(ep_row_key),
            Some(spec.parent_key),
            &pfx,
            &row_label,
            &human_rate(ep_rate),
            &human_bytes(ep_tot as f64),
            st,
        )
        .with_children(true);
        r.pct = pct_for(ep_tot, ep_rate);
        r.chart_key = Some(ep_tot_ck);
        r.root_pid = Some(spec.root_pid);
        rows.push(r);

        if !collapsed.contains(ep_row_key) {
            let ep_cont = format!("{}{}", spec.cont, if is_last { "   " } else { "│  " });

            let mut rxr = TreeRow::info(
                Some(ep_rx_rkey),
                Some(ep_row_key),
                &format!("{ep_cont}├─ "),
                "↓ Download",
                &human_rate(ep.rx_bps),
                &human_bytes(ep.session_rx_bytes as f64),
                st,
            );
            rxr.pct = pct_for(ep.session_rx_bytes, ep.rx_bps);
            rxr.chart_key = Some(ep_rx_ck);
            rxr.root_pid = Some(spec.root_pid);
            rows.push(rxr);

            let mut txr = TreeRow::info(
                Some(ep_tx_rkey),
                Some(ep_row_key),
                &format!("{ep_cont}└─ "),
                "↑ Upload",
                &human_rate(ep.tx_bps),
                &human_bytes(ep.session_tx_bytes as f64),
                st,
            );
            txr.pct = pct_for(ep.session_tx_bytes, ep.tx_bps);
            txr.chart_key = Some(ep_tx_ck);
            txr.root_pid = Some(spec.root_pid);
            rows.push(txr);
        }
    }
}

fn emit_single_process_row(
    sink: &mut TreeSink<'_>,
    pctx: &ProcEmitCtx<'_>,
    pct_str: String,
    pm: &ProcMetrics<'_>,
    branch: TreeBranch<'_>,
) {
    emit_single_process_row_ext(sink, pctx, pct_str, pm, None, None, branch);
}

fn emit_single_process_row_ext(
    sink: &mut TreeSink<'_>,
    pctx: &ProcEmitCtx<'_>,
    pct_str: String,
    pm: &ProcMetrics<'_>,
    strip_scope: Option<&str>,
    role_override: Option<&'static str>,
    branch: TreeBranch<'_>,
) {
    let parent_key = branch.parent;
    let pfx = branch.pfx;
    let cont = branch.cont;
    let sw_mode = pctx.sw_mode;
    let self_pid = pctx.self_pid;
    let cpu_tier_labels = pctx.cpu_tier_labels;
    let sw_pwr_denoms = pctx.sw_pwr_denoms;
    let p = pm.p;
    let dead = !p.alive;
    let key = sink.session.proc_key_for(p.pid);
    if !sink.session.labels.contains_key(key) {
        sink.collapsed.insert(key);
    }

    let sleep_tag = if pm.no_sleep { " [no-sleep]" } else { "" };
    let dead_tag = if dead { " [dead]" } else { "" };
    let trimmed_detail = trim_scope_prefix(&pm.detail_tag, strip_scope);
    let ctx_part = match (role_override, !trimmed_detail.is_empty()) {
        (Some(role), true) => format!(" · {role} · {trimmed_detail}"),
        (Some(role), false) => format!(" · {role}"),
        (None, true) => format!(" · {trimmed_detail}"),
        (None, false) => {
            if p.window_count > 0 {
                format!(" · {} win", p.window_count)
            } else {
                String::new()
            }
        }
    };
    let label = if p.pid > 0 {
        format!(
            "{}{} (pid {}){}{}",
            pm.clean_name, ctx_part, p.pid, sleep_tag, dead_tag
        )
    } else {
        format!("{}{}{}{}", pm.clean_name, ctx_part, sleep_tag, dead_tag)
    };

    let dkey = sink.session.proc_sub_key(p.pid, 5);
    let nkey = sink.session.proc_sub_key(p.pid, 6);
    let wkkey = sink.session.proc_sub_key(p.pid, 7);
    let mkey = sink.session.proc_sub_key(p.pid, 8);
    let mem_b = if dead { 0.0 } else { p.phys_mem_bytes as f64 };
    sink.session.current_by_key.insert(key, p.power_w as f64);
    sink.session.current_by_key.insert(mkey, mem_b);
    sink.session.current_by_key.insert(dkey, pm.disk_bps);
    sink.session.current_by_key.insert(nkey, pm.net_bps);
    sink.session.current_by_key.insert(wkkey, p.wakeups_per_sec);
    sink.session
        .labels
        .insert(mkey, format!("{label} [Memory]"));
    sink.session.labels.insert(dkey, format!("{label} [Disk]"));
    sink.session.labels.insert(nkey, format!("{label} [Net]"));
    sink.session
        .labels
        .insert(wkkey, format!("{label} [Wakeups]"));

    let insp = pm.inspector_line();
    for ck in [key, mkey, dkey, nkey, wkkey] {
        sink.session.inspector_by_key.insert(ck, insp.clone());
    }

    // Mode-scoped expandable children: ONLY details relevant to `sw_mode`!
    let has_pwr_breakdown = p.pcpu_power_w > 0.0005
        || p.ecpu_power_w > 0.0005
        || p.gpu_power_w > 0.0005
        || p.dram_power_w > 0.0005
        || p.ssd_power_w > 0.0005
        || pm.adj_pcpu_mj > 0.1
        || pm.adj_ecpu_mj > 0.1
        || pm.adj_gpu_mj > 0.1
        || pm.adj_dram_mj > 0.1
        || pm.adj_ssd_mj > 0.1;
    let has_mem_details =
        !dead && (p.peak_mem_bytes > 0 || p.phys_mem_bytes > 0 || pm.session_pageins > 0);
    let has_disk = pm.session_dr > 0 || pm.session_dw > 0 || pm.disk_bps > 0.0;
    let has_net =
        pm.session_rx > 0 || pm.session_tx > 0 || pm.net_bps > 0.0 || !pm.adj_endpoints.is_empty();
    let has_wk = pm.session_wk > 0 || p.wakeups_per_sec > 0.0;
    let proc_has_children = match sw_mode {
        SoftwareMode::Power => has_pwr_breakdown,
        SoftwareMode::Memory => has_mem_details,
        SoftwareMode::Disk => has_disk,
        SoftwareMode::Network => has_net,
        SoftwareMode::Wakeups => has_wk,
    };

    let self_bold = Style::default()
        .fg(SELF_PROC_COLOR)
        .add_modifier(Modifier::BOLD);
    let is_self_proc = !dead && p.pid == self_pid;
    let mut r = match sw_mode {
        SoftwareMode::Power => {
            let color = if dead {
                Color::DarkGray
            } else if is_self_proc {
                SELF_PROC_COLOR
            } else {
                power_color(p.power_w)
            };
            let st = if is_self_proc {
                self_bold
            } else {
                Style::default().fg(color)
            };
            let mut row = TreeRow::pw_est(
                key,
                Some(parent_key),
                pfx,
                &label,
                p.power_w,
                pm.adj_mj / 3600.0 / 1000.0,
                st,
            );
            row.wh_for_pct = None;
            row.current = fmt_adaptive_power_est(p.power_w);
            row.current_style = st;
            row
        }
        SoftwareMode::Memory => {
            let lbl_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                MEM_STYLE
            };
            let cur_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                MEM_STYLE
            };
            let mut row = TreeRow::info(
                Some(key),
                Some(parent_key),
                pfx,
                &label,
                &fmt_signed_rate(p.mem_delta_bps),
                &human_bytes(mem_b),
                lbl_style,
            );
            row.current_style = cur_style;
            row.chart_key = Some(mkey);
            row
        }
        SoftwareMode::Disk => {
            let lbl_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                DATA_STYLE
            };
            let cur_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                DATA_STYLE
            };
            let mut row = TreeRow::info(
                Some(key),
                Some(parent_key),
                pfx,
                &label,
                &human_rate(pm.disk_bps),
                &human_bytes((pm.session_dr + pm.session_dw) as f64),
                lbl_style,
            );
            row.current_style = cur_style;
            row.chart_key = Some(dkey);
            row
        }
        SoftwareMode::Network => {
            let lbl_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                DATA_STYLE
            };
            let cur_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                DATA_STYLE
            };
            let mut row = TreeRow::info(
                Some(key),
                Some(parent_key),
                pfx,
                &label,
                &human_rate(pm.net_bps),
                &human_bytes((pm.session_rx + pm.session_tx) as f64),
                lbl_style,
            );
            row.current_style = cur_style;
            row.chart_key = Some(nkey);
            row
        }
        SoftwareMode::Wakeups => {
            let lbl_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                WAKEUP_STYLE
            };
            let cur_style = if dead {
                DIM
            } else if is_self_proc {
                self_bold
            } else {
                WAKEUP_STYLE
            };
            let mut row = TreeRow::info(
                Some(key),
                Some(parent_key),
                pfx,
                &label,
                &fmt_wakeups_rate(p.wakeups_per_sec),
                &fmt_count(pm.session_wk),
                lbl_style,
            );
            row.current_style = cur_style;
            row.chart_key = Some(wkkey);
            row
        }
    }
    .with_children(proc_has_children);
    r.pct = pct_str;
    if !dead {
        r.pid = Some(p.pid);
        if p.window_count > 0 {
            r.window_pid = Some(p.pid);
        }
    }
    let start_len = sink.rows.len();
    sink.rows.push(r);

    if proc_has_children && !sink.collapsed.contains(key) {
        match sw_mode {
            SoftwareMode::Power => {
                let mut res_items: Vec<(u8, String, f32, f64)> = Vec::new();
                if p.pcpu_power_w > 0.0005 || pm.adj_pcpu_mj > 0.1 {
                    res_items.push((
                        9,
                        cpu_tier_labels.0.to_string(),
                        p.pcpu_power_w,
                        pm.adj_pcpu_mj,
                    ));
                }
                if p.ecpu_power_w > 0.0005 || pm.adj_ecpu_mj > 0.1 {
                    res_items.push((
                        10,
                        cpu_tier_labels.1.to_string(),
                        p.ecpu_power_w,
                        pm.adj_ecpu_mj,
                    ));
                }
                if p.gpu_power_w > 0.0005 || pm.adj_gpu_mj > 0.1 {
                    res_items.push((11, "GPU (Metal)".into(), p.gpu_power_w, pm.adj_gpu_mj));
                }
                if p.dram_power_w > 0.0005 || pm.adj_dram_mj > 0.1 {
                    res_items.push((17, "DRAM (Memory)".into(), p.dram_power_w, pm.adj_dram_mj));
                }
                if p.ssd_power_w > 0.0005 || pm.adj_ssd_mj > 0.1 {
                    res_items.push((12, "Storage (SSD)".into(), p.ssd_power_w, pm.adj_ssd_mj));
                }
                let n_res = res_items.len();
                for (ri, (kind, rlabel, rw, rmj)) in res_items.into_iter().enumerate() {
                    let skey = sink.session.proc_sub_key(p.pid, kind);
                    sink.session.current_by_key.insert(skey, rw as f64);
                    sink.session
                        .labels
                        .insert(skey, format!("{label} [{rlabel}]"));
                    let spfx = if ri + 1 == n_res {
                        format!("{cont}└─ ")
                    } else {
                        format!("{cont}├─ ")
                    };
                    let mut sr = TreeRow::pw_est(
                        skey,
                        Some(key),
                        &spfx,
                        &rlabel,
                        rw,
                        rmj / 3600.0 / 1000.0,
                        Style::default(),
                    );
                    sr.wh_for_pct = None;
                    let (sw_mj_denom, sw_pwr_denom) = sw_pwr_denoms;
                    if sw_mj_denom > 1e-3 && rmj > 0.0 {
                        sr.pct = fmt_pct((rmj / sw_mj_denom * 100.0) as f32);
                    } else if sw_mj_denom <= 1e-3 && sw_pwr_denom > 1e-6 && rw > 0.0 {
                        sr.pct = fmt_pct((rw as f64 / sw_pwr_denom * 100.0) as f32);
                    }
                    sr.current = fmt_adaptive_power_est(rw);
                    sink.rows.push(sr);
                }
            }
            SoftwareMode::Memory => {
                let has_pageins = pm.session_pageins > 0;
                let pk_pfx = if has_pageins {
                    format!("{cont}├─ ")
                } else {
                    format!("{cont}└─ ")
                };
                let pk_key = sink.session.proc_sub_key(p.pid, 13);
                let mut pkr = TreeRow::info(
                    Some(pk_key),
                    Some(key),
                    &pk_pfx,
                    "Peak Footprint",
                    "",
                    &human_bytes(p.peak_mem_bytes.max(p.phys_mem_bytes) as f64),
                    MEM_STYLE,
                );
                pkr.chart_key = Some(mkey);
                sink.rows.push(pkr);
                if has_pageins {
                    let pgi_key = sink.session.proc_sub_key(p.pid, 14);
                    let mut pgir = TreeRow::info(
                        Some(pgi_key),
                        Some(key),
                        &format!("{cont}└─ "),
                        "VM Page-ins",
                        "",
                        &fmt_count(pm.session_pageins),
                        MEM_STYLE,
                    );
                    pgir.chart_key = Some(mkey);
                    sink.rows.push(pgir);
                }
            }
            SoftwareMode::Disk => {
                let rkey = sink.session.proc_sub_key(p.pid, 1);
                let wkey = sink.session.proc_sub_key(p.pid, 2);
                sink.session.current_by_key.insert(rkey, p.disk_read_bps);
                sink.session.current_by_key.insert(wkey, p.disk_write_bps);
                sink.session
                    .labels
                    .insert(rkey, format!("{label} Disk Read"));
                sink.session
                    .labels
                    .insert(wkey, format!("{label} Disk Write"));
                let rr = TreeRow::info(
                    Some(rkey),
                    Some(key),
                    &format!("{cont}├─ "),
                    "Disk Read",
                    &human_rate(p.disk_read_bps),
                    &human_bytes(pm.session_dr as f64),
                    DATA_STYLE,
                );
                sink.rows.push(rr);

                let wr = TreeRow::info(
                    Some(wkey),
                    Some(key),
                    &format!("{cont}└─ "),
                    "Disk Write",
                    &human_rate(p.disk_write_bps),
                    &human_bytes(pm.session_dw as f64),
                    DATA_STYLE,
                );
                sink.rows.push(wr);
            }
            SoftwareMode::Network => {
                let proc_eps = prepare_display_endpoints(
                    &[pm.adj_endpoints.as_slice()],
                    (pm.session_rx, pm.session_tx, pm.net_rx_bps, pm.net_tx_bps),
                    pctx.proc_slice,
                    pctx.quiet,
                );
                let has_named_hosts = proc_eps.iter().any(|ep| ep.host != OTHER_HOSTS_LABEL);
                if has_named_hosts {
                    emit_net_endpoint_rows(
                        sink,
                        &proc_eps,
                        NetEndpointEmitSpec {
                            scope_kind: 0,
                            id: p.pid,
                            sub_id: 0,
                            parent_key: key,
                            owner_label: &label,
                            cont,
                            has_trailing_siblings: false,
                            dead,
                            root_pid: pm.root_pid,
                            sw_net_denoms: pctx.sw_net_denoms,
                            owner_net: ((pm.session_rx + pm.session_tx) as f64, pm.net_bps),
                        },
                    );
                } else {
                    let rxkey = sink.session.proc_sub_key(p.pid, 3);
                    let txkey = sink.session.proc_sub_key(p.pid, 4);
                    let rx_bps = pm.net_rx_bps;
                    let tx_bps = pm.net_tx_bps;
                    sink.session.current_by_key.insert(rxkey, rx_bps);
                    sink.session.current_by_key.insert(txkey, tx_bps);
                    sink.session
                        .labels
                        .insert(rxkey, format!("{label} ↓ Download"));
                    sink.session
                        .labels
                        .insert(txkey, format!("{label} ↑ Upload"));
                    let io_style = if dead { DIM } else { DATA_STYLE };
                    let rxr = TreeRow::info(
                        Some(rxkey),
                        Some(key),
                        &format!("{cont}├─ "),
                        "↓ Download",
                        &human_rate(rx_bps),
                        &human_bytes(pm.session_rx as f64),
                        io_style,
                    );
                    sink.rows.push(rxr);

                    let txr = TreeRow::info(
                        Some(txkey),
                        Some(key),
                        &format!("{cont}└─ "),
                        "↑ Upload",
                        &human_rate(tx_bps),
                        &human_bytes(pm.session_tx as f64),
                        io_style,
                    );
                    sink.rows.push(txr);
                }
            }
            SoftwareMode::Wakeups => {
                let wintr_key = sink.session.proc_sub_key(p.pid, 15);
                let mut ir = TreeRow::info(
                    Some(wintr_key),
                    Some(key),
                    &format!("{cont}├─ "),
                    "Core / Timer Interrupts",
                    &fmt_wakeups_rate(p.wakeups_per_sec),
                    &fmt_count(pm.session_wk),
                    WAKEUP_STYLE,
                );
                ir.chart_key = Some(wkkey);
                sink.rows.push(ir);

                let wpkg_key = sink.session.proc_sub_key(p.pid, 16);
                let mut pr = TreeRow::info(
                    Some(wpkg_key),
                    Some(key),
                    &format!("{cont}└─ "),
                    "Package Deep-Idle Exits",
                    &fmt_wakeups_rate(p.pkg_wakeups_per_sec),
                    &fmt_count(pm.session_pkg_wk),
                    WAKEUP_STYLE,
                );
                pr.chart_key = Some(wkkey);
                sink.rows.push(pr);
            }
        }
    }
    for row in &mut sink.rows[start_len..] {
        row.root_pid = Some(pm.root_pid);
    }
}
