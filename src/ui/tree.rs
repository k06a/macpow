use crate::ui::format::*;
use crate::ui::state::*;
use crate::ui::temp_map::{selected_cpu_core_temps, temps_by_category};
use macpow::metrics::assign_usb_port_power;
use macpow::types::*;
use ratatui::style::{Color, Modifier, Style};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PowerPrefix {
    Exact,
    Estimated,
    MaxBound,
}

pub struct TreeRow {
    pub prefix: String,
    pub label: String,
    pub freq: String,
    pub temp: String,
    pub mem: String,
    pub current: String,
    pub total: String,
    pub label_style: Style,
    pub current_style: Style,
    pub key: Option<&'static str>,
    pub chart_key: Option<&'static str>,
    pub parent: Option<&'static str>,
    pub has_children: bool,
    pub pinned: bool,
    pub is_sep: bool,
}

impl TreeRow {
    #[allow(clippy::too_many_arguments)]
    pub fn pw(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        style: Style,
        pinned: bool,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            watts,
            wh,
            "",
            "",
            style,
            pinned,
            PowerPrefix::Exact,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pw_est(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        style: Style,
        pinned: bool,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            watts,
            wh,
            "",
            "",
            style,
            pinned,
            PowerPrefix::Estimated,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pw_max(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        style: Style,
        pinned: bool,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            watts,
            wh,
            "",
            "",
            style,
            pinned,
            PowerPrefix::MaxBound,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pw_full(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        freq: &str,
        temp: &str,
        style: Style,
        pinned: bool,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            watts,
            wh,
            freq,
            temp,
            style,
            pinned,
            PowerPrefix::Exact,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pw_full_est(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        freq: &str,
        temp: &str,
        style: Style,
        pinned: bool,
    ) -> Self {
        Self::pw_inner(
            key,
            parent,
            prefix,
            label,
            watts,
            wh,
            freq,
            temp,
            style,
            pinned,
            PowerPrefix::Estimated,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn pw_inner(
        key: &'static str,
        parent: Option<&'static str>,
        prefix: &str,
        label: &str,
        watts: f32,
        wh: f64,
        freq: &str,
        temp: &str,
        style: Style,
        pinned: bool,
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
            PowerPrefix::Estimated => {
                let s = fmt_wh(wh);
                format!("≈{}", s.trim_start())
            }
            PowerPrefix::MaxBound => {
                let s = fmt_wh(wh);
                format!("≤{}", s.trim_start())
            }
        };
        Self {
            prefix: prefix.to_string(),
            label: label.to_string(),
            freq: freq.to_string(),
            temp: temp.to_string(),
            mem: String::new(),
            current,
            total,
            label_style: style.fg(style.fg.unwrap_or(power_color(w.abs()))),
            current_style: Style::default().fg(power_color(w.abs())),
            key: Some(key),
            chart_key: Some(key),
            parent,
            has_children: false,
            pinned,
            is_sep: false,
        }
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
            prefix: prefix.to_string(),
            label: label.to_string(),
            freq: String::new(),
            temp: String::new(),
            mem: String::new(),
            current: current.to_string(),
            total: total.to_string(),
            label_style: style,
            current_style: style,
            key,
            chart_key: key,
            parent,
            has_children: false,
            pinned: false,
            is_sep: false,
        }
    }

    pub fn separator() -> Self {
        Self {
            prefix: String::new(),
            label: String::new(),
            freq: String::new(),
            temp: String::new(),
            mem: String::new(),
            current: String::new(),
            total: String::new(),
            label_style: DIM,
            current_style: DIM,
            key: None,
            chart_key: None,
            parent: None,
            has_children: false,
            pinned: false,
            is_sep: true,
        }
    }

    pub fn with_children(mut self, has_children: bool) -> Self {
        self.has_children = has_children;
        self
    }
}

/// Split per-logical-CPU usage into (low tier, top tier), in logical order.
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

/// Row label for a CPU tier: `"E-Cores"`, `"P-Cores"`, `"S-Cores"`.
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

/// Format temperature average and `(min–max)` envelope (omitting `(X–X)` noise
/// when rounded min equals rounded max, e.g. single-sensor categories at start).
fn format_temp_envelope(vals: &[f32], bounds: Option<(f32, f32)>) -> String {
    if vals.is_empty() {
        return String::new();
    }
    let avg = vals.iter().sum::<f32>() / vals.len() as f32;
    let cur_min = vals.iter().copied().fold(f32::INFINITY, f32::min);
    let cur_max = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let (lo, hi) = match bounds {
        Some((bmin, bmax)) => (cur_min.min(bmin), cur_max.max(bmax)),
        None => (cur_min, cur_max),
    };
    if (lo.round() as i32) < (hi.round() as i32) {
        format!("{:.0}°C ({:.0}–{:.0})", avg, lo, hi)
    } else {
        format!("{:.0}°C", avg)
    }
}

/// Builds ONLY the currently visible rows in $O(V)$ without constructing
/// hidden subtrees or running $O(N^2)$ parent-chain visibility scans.
#[allow(clippy::too_many_arguments)]
pub fn build_visible_rows(
    m: &Metrics,
    s: &MetricsSma,
    session: &mut SessionState,
    collapsed: &mut HashSet<&'static str>,
    pinned: &[&'static str],
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    machine_name: &str,
    term_height: u16,
) -> Vec<TreeRow> {
    let pin = |key: &str| -> bool { pinned.contains(&key) };
    let is_open =
        |key: &str, collapsed: &HashSet<&'static str>| -> bool { !collapsed.contains(key) };

    let c = &m.cumulative;
    let b = session.baseline.clone();

    let e_count: usize = m.soc.ecpu_clusters.iter().map(|cl| cl.cores.len()).sum();
    let p_count = m.soc.pcpu_cluster.cores.len();
    let (e_temps, p_temps) = selected_cpu_core_temps(&m.temperatures, e_count, p_count);
    let mut temp_groups = temps_by_category(&m.temperatures);
    let cpu_display_temps: Vec<f32> = e_temps
        .iter()
        .chain(p_temps.iter())
        .map(|(v, _)| *v)
        .collect();
    if !cpu_display_temps.is_empty() {
        temp_groups.insert("CPU".to_string(), cpu_display_temps);
    }
    let temps_pending = m.temperatures.is_empty();
    let temp_bounds = session.temp_bounds.clone();
    let temp_info = |cat: &str| -> String {
        temp_groups
            .get(cat)
            .map(|v| format_temp_envelope(v, temp_bounds.get(cat).copied()))
            .unwrap_or_else(|| {
                if temps_pending {
                    "pending…".into()
                } else {
                    String::new()
                }
            })
    };

    let mut rows: Vec<TreeRow> = Vec::with_capacity(96);
    rows.push(TreeRow::separator());

    // ── Power Adapter
    if m.adapter.connected {
        let has_pdtr = m.adapter_power_w > 0.0;
        let (adapter_w, adapter_wh) = if has_pdtr {
            (
                m.adapter_power_w,
                session.wh_diff(c.adapter_smc_wh, b.adapter_smc_wh),
            )
        } else {
            (s.adapter.get(), session.adapter_est_wh)
        };
        session.current_by_key.insert("adapter", adapter_w as f64);
        let adapter_label = if m.adapter.is_wireless {
            format!("Power Adapter {}W (wireless)", m.adapter.watts)
        } else {
            format!(
                "Power Adapter {}W ({:.1}V × {:.1}A)",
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
        rows.push(row_fn(
            "adapter",
            None,
            "",
            &adapter_label,
            adapter_w,
            adapter_wh,
            Style::default().fg(LOW_POWER_GREEN),
            pin("adapter"),
        ));
    }

    // ── Battery
    if m.battery.present && m.battery.max_capacity > 0 {
        let batt_w = s.battery.get();
        session
            .current_by_key
            .insert("battery", batt_w.abs() as f64);
        let t = m.battery.time_remaining_min;
        let has_time = t > 0;
        let effectively_charging = m.battery.external_connected && m.battery.drain_w < 0.0;
        let charged_wh = session.wh_diff(c.battery_charged_wh, b.battery_charged_wh);
        let drained_wh = session.wh_diff(c.battery_drained_wh, b.battery_drained_wh);
        let (display_w, display_wh, charge_status, batt_style) = if m.battery.external_connected {
            let status = if effectively_charging && has_time {
                format!("full in {}h {:02}m", t / 60, t % 60)
            } else if effectively_charging {
                "charging…".into()
            } else {
                "on power".into()
            };
            (
                batt_w.abs(),
                charged_wh,
                status,
                Style::default().fg(LOW_POWER_GREEN),
            )
        } else {
            (
                -batt_w.abs(),
                -drained_wh,
                if has_time {
                    format!("{}h {:02}m remaining", t / 60, t % 60)
                } else {
                    "estimating…".into()
                },
                Style::default().fg(power_color(batt_w.abs())),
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
            "Battery {:.0}% ({}{}{}{})",
            m.battery.percent, charge_status, health_str, cycle_str, capacity_str,
        );
        rows.push(TreeRow::pw_full(
            "battery",
            None,
            "",
            &batt_label,
            display_w,
            display_wh,
            "",
            &temp_info("Battery"),
            batt_style,
            pin("battery"),
        ));
    }

    // ── Bluetooth accessories with battery status (stable keys so cursor stays put)
    for (bi, d) in m
        .bluetooth_devices
        .iter()
        .filter(|d| !d.batteries.is_empty())
        .enumerate()
    {
        let bat = d
            .batteries
            .iter()
            .map(|(l, p)| {
                if l.is_empty() {
                    strip_control_chars(p)
                } else {
                    format!("{}: {}", strip_control_chars(l), strip_control_chars(p))
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let clean_name = strip_control_chars(&d.name);
        let clean_type = strip_control_chars(&d.minor_type);
        let label = if clean_type.is_empty() {
            format!("{clean_name} [{bat}]")
        } else {
            format!("{clean_name} {clean_type} [{bat}]")
        };
        rows.push(TreeRow::info(
            Some(bt_header_key(bi)),
            None,
            "",
            &label,
            "",
            "",
            DIM,
        ));
    }

    rows.push(TreeRow::separator());

    // ── Precompute subsystem powers & Wh to keep the hardware tree additive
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

    let ssd_w = s.ssd.get();
    let ssd_wh = session.wh_diff(c.ssd_wh, b.ssd_wh);

    let has_pdbr = m.backlight_power_w > 0.0;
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

    let kbd_w = s.keyboard.get();
    let kbd_wh = session.wh_diff(c.keyboard_wh, b.keyboard_wh);
    let audio_w = s.audio.get();
    let audio_wh = session.wh_diff(c.audio_wh, b.audio_wh);
    let fans_w = s.fan_total.get();
    let fans_wh = session.wh_diff(c.fans_wh, b.fans_wh);

    let (usb_total_w, usb_is_measured) = total_usb_watts(m);
    let usb_devs_wh: f64 = m
        .usb_devices
        .iter()
        .filter(|d| d.location_id != 0)
        .map(|d| {
            let cur = c.usb_device_wh.get(&d.location_id).copied().unwrap_or(0.0);
            let base = b.usb_device_wh.get(&d.location_id).copied().unwrap_or(0.0);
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
    let usb_total_wh = if m.usb_power_smc_w > 0.0 {
        session.wh_diff(c.usb_smc_wh, b.usb_smc_wh)
    } else {
        usb_devs_wh + usb_orphans_wh
    };

    let has_wipm = m.wifi_power_w > 0.0;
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
    let periph_w = wifi_w + bt_w + pcie_w + usb_total_w;
    let periph_wh = wifi_wh + bt_wh + pcie_wh + usb_total_wh;

    let sys_w = s.sys.get();
    let sys_wh = session.wh_diff(c.sys_wh, b.sys_wh);
    let accounted_w = soc_w + ssd_w + disp_w + kbd_w + audio_w + fans_w + periph_w;
    let accounted_wh = soc_wh + ssd_wh + disp_wh + kbd_wh + audio_wh + fans_wh + periph_wh;
    let rest_w = (sys_w - accounted_w).max(0.0);
    let rest_wh = (sys_wh - accounted_wh).max(0.0);
    let show_rest = rest_w > 0.05;

    session.current_by_key.insert("system", sys_w as f64);
    session.current_by_key.insert("soc", soc_w as f64);
    session.current_by_key.insert("ssd", ssd_w as f64);
    session.current_by_key.insert("display", disp_w as f64);
    session.current_by_key.insert("backlight", bl_w as f64);
    session
        .current_by_key
        .insert("display_soc", disp_soc_w as f64);
    session
        .current_by_key
        .insert("display_ext", disp_ext_w as f64);
    session.current_by_key.insert("keyboard", kbd_w as f64);
    session.current_by_key.insert("audio", audio_w as f64);
    session.current_by_key.insert("fans", fans_w as f64);
    session
        .current_by_key
        .insert("peripherals", periph_w as f64);
    session.current_by_key.insert("pcie", pcie_w as f64);
    session.current_by_key.insert("wifi", wifi_w as f64);
    session.current_by_key.insert("bluetooth", bt_w as f64);
    session.current_by_key.insert("usb", usb_total_w as f64);
    session.current_by_key.insert("rest_of_sys", rest_w as f64);

    // ── Root: machine name with system total (SMC PSTR)
    rows.push(
        TreeRow::pw(
            "system",
            None,
            "",
            machine_name,
            sys_w,
            sys_wh,
            BOLD,
            pin("system"),
        )
        .with_children(true),
    );

    if is_open("system", collapsed) {
        let last_section = if show_rest {
            "rest_of_sys"
        } else {
            "peripherals"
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
        let soc_pending = m.soc.total_w == 0.0 && m.soc.ecpu_clusters.is_empty();
        if soc_pending {
            rows.push(TreeRow::pw(
                "soc",
                Some("system"),
                t("soc"),
                "SoC (pending…)",
                0.0,
                0.0,
                PENDING,
                pin("soc"),
            ));
        } else {
            let cp = cont_of("soc");
            let soc_label = if m.soc.cpu_unavailable {
                "SoC (GPU only)"
            } else if m.soc.rails_unavailable {
                "SoC (CPU + GPU only)"
            } else {
                "SoC"
            };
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
                    soc_label,
                    soc_w,
                    soc_wh,
                    BOLD,
                    pin("soc"),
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
                    TreeRow::pw_full_est
                } else {
                    TreeRow::pw_full
                };
                let core_row = if m.soc.cores_estimated {
                    TreeRow::pw_full_est
                } else {
                    TreeRow::pw_full
                };
                let cpu_row = if m.soc.cpu_estimated {
                    TreeRow::pw_full_est
                } else {
                    TreeRow::pw_full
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
                let cpu_note = if m.soc.cpu_unavailable {
                    ", power n/a"
                } else {
                    ""
                };

                let cpu_w = s.cpu.get();
                session.current_by_key.insert("cpu", cpu_w as f64);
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
                        "",
                        &temp_info("CPU"),
                        Style::default(),
                        pin("cpu"),
                    )
                    .with_children(total_cores > 0),
                );

                if is_open("cpu", collapsed) {
                    let e_vals: Vec<f32> = e_temps.iter().map(|(v, _)| *v).collect();
                    let p_vals: Vec<f32> = p_temps.iter().map(|(v, _)| *v).collect();
                    let e_avg_temp = format_temp_envelope(&e_vals, None);
                    let p_avg_temp = format_temp_envelope(&p_vals, None);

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
                            &fmt_freq(s.ecpu_freq.get()),
                            &e_avg_temp,
                            Style::default(),
                            pin("ecpu"),
                        )
                        .with_children(e_count > 0),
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
                            let key = proc_key(&mut session.proc_keys, -(ci as i32 + 1000));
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
                                "",
                                &temp,
                                Style::default(),
                                pin(key),
                            );
                            if m.soc.cores_estimated {
                                row.total.clear();
                            }
                            rows.push(row);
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
                            &fmt_freq(s.pcpu_freq.get()),
                            &p_avg_temp,
                            Style::default(),
                            pin("pcpu"),
                        )
                        .with_children(p_count > 0),
                    );

                    if is_open("pcpu", collapsed) {
                        let pcpu_cont = format!("{cp}│     ");
                        for (ci, core) in m.soc.pcpu_cluster.cores.iter().enumerate() {
                            let pfx = if ci + 1 == m.soc.pcpu_cluster.cores.len() {
                                format!("{pcpu_cont}└─ ")
                            } else {
                                format!("{pcpu_cont}├─ ")
                            };
                            let key = proc_key(&mut session.proc_keys, -(ci as i32 + 2000));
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
                                "",
                                &temp,
                                Style::default(),
                                pin(key),
                            );
                            if m.soc.cores_estimated {
                                row.total.clear();
                            }
                            rows.push(row);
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
                rows.push(
                    TreeRow::pw_full(
                        "gpu",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        &gpu_label,
                        gpu_w,
                        gpu_wh,
                        &fmt_freq(s.gpu_freq.get()),
                        &temp_info("GPU"),
                        Style::default(),
                        pin("gpu"),
                    )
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
                } else {
                    let ane_w = s.ane.get();
                    session.current_by_key.insert("ane", ane_w as f64);
                    let ane_has_parts = m.soc.ane_parts.len() > 1;
                    rows.push(
                        TreeRow::pw_full(
                            "ane",
                            Some("soc"),
                            &format!("{cp}├─ "),
                            "ANE",
                            ane_w,
                            ane_wh,
                            "",
                            &temp_info("ANE"),
                            Style::default(),
                            pin("ane"),
                        )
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
                            let key = proc_key(&mut session.proc_keys, -(ai as i32 + 3000));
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
                                pin(key),
                            ));
                        }
                    }
                }

                let dram_name = if m.dram_gb > 0 {
                    format!("DRAM ({} GB)", m.dram_gb)
                } else {
                    "DRAM".into()
                };
                let dram_mem = if m.mem_used_gb > 0.0 {
                    format!("{:.1} GB", m.mem_used_gb)
                } else {
                    String::new()
                };
                if no_rails {
                    let mut r =
                        unavailable("dram", &format!("{cp}├─ "), &dram_name, temp_info("Memory"));
                    r.mem = dram_mem;
                    rows.push(r);
                    rows.push(unavailable(
                        "fabric",
                        &format!("{cp}└─ "),
                        "GPU SRAM, Media, ISP, Fabric",
                        String::new(),
                    ));
                } else {
                    let dram_w = s.dram.get();
                    session.current_by_key.insert("dram", dram_w as f64);
                    let mut r = TreeRow::pw_full(
                        "dram",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        &dram_name,
                        dram_w,
                        dram_wh,
                        "",
                        &temp_info("Memory"),
                        Style::default(),
                        pin("dram"),
                    );
                    r.mem = dram_mem;
                    rows.push(r);
                }

                if !no_rails && !m.soc.rails_merged {
                    let gs_w = s.gpu_sram.get();
                    let med_w = s.media.get();
                    let isp_w = s.isp.get();
                    session.current_by_key.insert("gpu_sram", gs_w as f64);
                    session.current_by_key.insert("media", med_w as f64);
                    session.current_by_key.insert("isp", isp_w as f64);
                    rows.push(TreeRow::pw(
                        "gpu_sram",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        "GPU SRAM (SLC)",
                        gs_w,
                        gpu_sram_wh,
                        Style::default(),
                        pin("gpu_sram"),
                    ));
                    rows.push(TreeRow::pw(
                        "media",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        "Media Engine",
                        med_w,
                        media_wh,
                        Style::default(),
                        pin("media"),
                    ));
                    rows.push(TreeRow::pw(
                        "isp",
                        Some("soc"),
                        &format!("{cp}├─ "),
                        "Camera (ISP)",
                        isp_w,
                        isp_wh,
                        Style::default(),
                        pin("isp"),
                    ));
                }

                if !no_rails {
                    let fab_w = s.fabric.get();
                    session.current_by_key.insert("fabric", fab_w as f64);
                    rows.push(TreeRow::pw(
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
                        pin("fabric"),
                    ));
                }
            }
        }

        // ── SSD
        let ssd_temps: Vec<&TempSensor> = m
            .temperatures
            .iter()
            .filter(|t| t.category == "SSD")
            .collect();
        let ctrl_temps: Vec<f32> = ssd_temps
            .iter()
            .filter(|t| t.key.ends_with('P'))
            .map(|t| t.value_celsius)
            .collect();
        let nand_temps: Vec<f32> = ssd_temps
            .iter()
            .filter(|t| !t.key.ends_with('P'))
            .map(|t| t.value_celsius)
            .collect();
        let ssd_temp_str = if !ctrl_temps.is_empty() {
            format_temp_envelope(&ctrl_temps, temp_bounds.get("SSD").copied())
        } else {
            temp_info("SSD")
        };
        let ssd_label = if m.ssd_model.is_empty() {
            "SSD".into()
        } else {
            format!("SSD ({})", strip_control_chars(&m.ssd_model))
        };
        rows.push(
            TreeRow::pw_full_est(
                "ssd",
                Some("system"),
                t("ssd"),
                &ssd_label,
                ssd_w,
                ssd_wh,
                "",
                &ssd_temp_str,
                BOLD,
                pin("ssd"),
            )
            .with_children(true),
        );
        if is_open("ssd", collapsed) {
            let sc = cont_of("ssd");
            if !ctrl_temps.is_empty() {
                let mut r = TreeRow::info(
                    Some("ssd_ctrl"),
                    Some("ssd"),
                    &format!("{sc}├─ "),
                    "Controller",
                    "",
                    "",
                    Style::default().fg(LOW_POWER_GREEN),
                );
                r.temp = format_temp_envelope(&ctrl_temps, None);
                rows.push(r);
            }
            let mut nand_row = TreeRow::info(
                Some("ssd_nand"),
                Some("ssd"),
                &format!("{sc}└─ "),
                "NAND Flash",
                "",
                "",
                Style::default().fg(LOW_POWER_GREEN),
            )
            .with_children(true);
            nand_row.temp = format_temp_envelope(&nand_temps, None);
            rows.push(nand_row);

            if is_open("ssd_nand", collapsed) {
                session
                    .current_by_key
                    .insert("disk_read", m.disk.read_bytes_per_sec);
                session
                    .current_by_key
                    .insert("disk_write", m.disk.write_bytes_per_sec);
                let mut r = TreeRow::info(
                    Some("disk_read"),
                    Some("ssd_nand"),
                    &format!("{sc}   ├─ "),
                    "Read",
                    &human_rate(m.disk.read_bytes_per_sec),
                    &human_bytes(session.bytes_diff(c.disk_read_bytes, b.disk_read_bytes)),
                    DATA_STYLE,
                );
                r.pinned = pin("disk_read");
                rows.push(r);

                let mut r = TreeRow::info(
                    Some("disk_write"),
                    Some("ssd_nand"),
                    &format!("{sc}   └─ "),
                    "Write",
                    &human_rate(m.disk.write_bytes_per_sec),
                    &human_bytes(session.bytes_diff(c.disk_write_bytes, b.disk_write_bytes)),
                    DATA_STYLE,
                );
                r.pinned = pin("disk_write");
                rows.push(r);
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
                format!(" {}", parts.join(" · "))
            } else {
                String::new()
            };
            let name = if m.display.available {
                format!(
                    "Display{} ({:.0}% brightness)",
                    size_str, m.display.brightness_pct
                )
            } else {
                "Display (off)".into()
            };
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
                pin("display"),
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
                    pin("backlight"),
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
                        pin("display_soc"),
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
                        pin("display_ext"),
                    ));
                }
            }
        }

        // ── Keyboard
        rows.push(TreeRow::pw_est(
            "keyboard",
            Some("system"),
            t("keyboard"),
            &format!("Keyboard ({:.0}% brightness)", m.keyboard.brightness_pct),
            kbd_w,
            kbd_wh,
            BOLD,
            pin("keyboard"),
        ));

        // ── Trackpad
        {
            let tp_temps: Vec<&TempSensor> = m
                .temperatures
                .iter()
                .filter(|t| t.category == "Trackpad")
                .collect();
            if !tp_temps.is_empty() {
                let all_vals: Vec<f32> = tp_temps.iter().map(|t| t.value_celsius).collect();
                let tp_temp = format_temp_envelope(&all_vals, temp_bounds.get("Trackpad").copied());
                let module = tp_temps.iter().find(|t| t.key == "TPMP");
                let surface = tp_temps.iter().find(|t| t.key == "TPSP");
                let has_tp_children = module.is_some() || surface.is_some();

                let mut r = TreeRow::info(
                    Some("trackpad"),
                    Some("system"),
                    t("trackpad"),
                    "Trackpad",
                    "",
                    "",
                    Style::default().fg(LOW_POWER_GREEN),
                )
                .with_children(has_tp_children);
                r.temp = tp_temp;
                rows.push(r);

                if has_tp_children && is_open("trackpad", collapsed) {
                    let tc = cont_of("trackpad");
                    if let Some(m_temp) = module {
                        let pfx = if surface.is_some() {
                            format!("{tc}├─ ")
                        } else {
                            format!("{tc}└─ ")
                        };
                        let mut r = TreeRow::info(
                            Some("tp_module"),
                            Some("trackpad"),
                            &pfx,
                            "Module",
                            "",
                            "",
                            Style::default().fg(LOW_POWER_GREEN),
                        );
                        r.temp = format!("{:.0}°C", m_temp.value_celsius);
                        rows.push(r);
                    }
                    if let Some(s_temp) = surface {
                        let mut r = TreeRow::info(
                            Some("tp_surface"),
                            Some("trackpad"),
                            &format!("{tc}└─ "),
                            "Surface",
                            "",
                            "",
                            Style::default().fg(LOW_POWER_GREEN),
                        );
                        r.temp = format!("{:.0}°C", s_temp.value_celsius);
                        rows.push(r);
                    }
                }
            }
        }

        // ── Audio
        let audio_status = match (m.audio.device_active, m.audio.playing, m.audio.volume_pct) {
            (false, _, _) => "off".into(),
            (_, true, Some(v)) => format!(
                "{v:.0}% volume{}",
                if m.audio.muted { " muted" } else { ", playing" }
            ),
            (_, true, None) => "playing".into(),
            (_, false, _) => "idle".into(),
        };
        rows.push(TreeRow::pw_est(
            "audio",
            Some("system"),
            t("audio"),
            &format!("Audio ({audio_status})"),
            audio_w,
            audio_wh,
            BOLD,
            pin("audio"),
        ));

        // ── Fans
        if m.fans.is_empty() {
            rows.push(TreeRow::pw_est(
                "fans",
                Some("system"),
                t("fans"),
                "Fans (pending…)",
                0.0,
                0.0,
                PENDING,
                pin("fans"),
            ));
        } else {
            rows.push(
                TreeRow::pw_est(
                    "fans",
                    Some("system"),
                    t("fans"),
                    "Fans",
                    fans_w,
                    fans_wh,
                    BOLD,
                    pin("fans"),
                )
                .with_children(true),
            );
            if is_open("fans", collapsed) {
                let fc = cont_of("fans");
                for (i, fan) in m.fans.iter().enumerate() {
                    let pfx = if i + 1 == m.fans.len() {
                        format!("{fc}└─ ")
                    } else {
                        format!("{fc}├─ ")
                    };
                    let fkey = fan_key(i);
                    session
                        .current_by_key
                        .insert(fkey, fan.estimated_power_w as f64);
                    let fan_wh_val = session.wh_diff(
                        c.per_fan_wh.get(i).copied().unwrap_or(0.0),
                        b.per_fan_wh.get(i).copied().unwrap_or(0.0),
                    );
                    rows.push(TreeRow::pw_est(
                        fkey,
                        Some("fans"),
                        &pfx,
                        &format!(
                            "{} ({:.0}/{:.0} RPM)",
                            strip_control_chars(&fan.name),
                            fan.actual_rpm,
                            fan.max_rpm
                        ),
                        fan.estimated_power_w,
                        fan_wh_val,
                        Style::default(),
                        pin(fkey),
                    ));
                }
            }
        }

        // ── Peripherals
        rows.push(
            TreeRow::pw_est(
                "peripherals",
                Some("system"),
                t("peripherals"),
                "Peripherals",
                periph_w,
                periph_wh,
                BOLD,
                pin("peripherals"),
            )
            .with_children(true),
        );

        if is_open("peripherals", collapsed) {
            let pc = cont_of("peripherals");
            rows.push(TreeRow::pw(
                "pcie",
                Some("peripherals"),
                &format!("{pc}├─ "),
                "Thunderbolt/PCIe",
                pcie_w,
                pcie_wh,
                Style::default(),
                pin("pcie"),
            ));

            // Ethernet
            if m.ethernet.connected {
                let clean_eth_iface = strip_control_chars(&m.ethernet.interface_name);
                let eth_iface = if clean_eth_iface.is_empty() {
                    String::new()
                } else {
                    format!("{clean_eth_iface}, ")
                };
                let eth_label = if m.ethernet.link_speed_mbps >= 1000 {
                    format!(
                        "Ethernet ({}{} Gbps)",
                        eth_iface,
                        m.ethernet.link_speed_mbps / 1000
                    )
                } else if m.ethernet.link_speed_mbps > 0 {
                    format!(
                        "Ethernet ({}{} Mbps)",
                        eth_iface, m.ethernet.link_speed_mbps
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
                    let mut r = TreeRow::info(
                        Some("eth_down"),
                        Some("ethernet"),
                        &format!("{pc}│  ├─ "),
                        "↓ Download",
                        &human_rate(down_bps),
                        &human_bytes(session.bytes_diff(c.eth_down_bytes, b.eth_down_bytes)),
                        DATA_STYLE,
                    );
                    r.pinned = pin("eth_down");
                    rows.push(r);

                    let mut r = TreeRow::info(
                        Some("eth_up"),
                        Some("ethernet"),
                        &format!("{pc}│  └─ "),
                        "↑ Upload",
                        &human_rate(up_bps),
                        &human_bytes(session.bytes_diff(c.eth_up_bytes, b.eth_up_bytes)),
                        DATA_STYLE,
                    );
                    r.pinned = pin("eth_up");
                    rows.push(r);
                }
            }

            // WiFi (includes Wireless SMC temperature `TW0P` when present)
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
                TreeRow::pw_full
            } else {
                TreeRow::pw_full_est
            };
            let wifi_temp = if temps_pending {
                String::new()
            } else {
                temp_info("Wireless")
            };
            rows.push(
                wifi_fn(
                    "wifi",
                    Some("peripherals"),
                    &format!("{pc}├─ "),
                    &wifi_name,
                    wifi_w,
                    wifi_wh,
                    "",
                    &wifi_temp,
                    wifi_style,
                    pin("wifi"),
                )
                .with_children(wifi_has_traffic),
            );
            if wifi_has_traffic && is_open("wifi", collapsed) {
                let down_bps = s.wifi_down.get() as f64;
                let up_bps = s.wifi_up.get() as f64;
                session.current_by_key.insert("wifi_down", down_bps);
                session.current_by_key.insert("wifi_up", up_bps);
                let mut r = TreeRow::info(
                    Some("wifi_down"),
                    Some("wifi"),
                    &format!("{pc}│  ├─ "),
                    "↓ Download",
                    &human_rate(down_bps),
                    &human_bytes(wifi_eth_bytes),
                    DATA_STYLE,
                );
                r.pinned = pin("wifi_down");
                rows.push(r);

                let mut r = TreeRow::info(
                    Some("wifi_up"),
                    Some("wifi"),
                    &format!("{pc}│  └─ "),
                    "↑ Upload",
                    &human_rate(up_bps),
                    &human_bytes(session.bytes_diff(c.wifi_up_bytes, b.wifi_up_bytes)),
                    DATA_STYLE,
                );
                r.pinned = pin("wifi_up");
                rows.push(r);
            }

            // Bluetooth
            let bt_has_devs = !m.bluetooth_devices.is_empty();
            let bt_name = if bt_has_devs {
                format!("Bluetooth ({} devices)", m.bluetooth_devices.len())
            } else {
                "Bluetooth".into()
            };
            rows.push(
                TreeRow::pw_est(
                    "bluetooth",
                    Some("peripherals"),
                    &format!("{pc}├─ "),
                    &bt_name,
                    bt_w,
                    bt_wh,
                    Style::default(),
                    pin("bluetooth"),
                )
                .with_children(bt_has_devs),
            );
            if bt_has_devs && is_open("bluetooth", collapsed) {
                for (i, d) in m.bluetooth_devices.iter().enumerate() {
                    let pfx = if i + 1 == m.bluetooth_devices.len() {
                        format!("{pc}│  └─ ")
                    } else {
                        format!("{pc}│  ├─ ")
                    };
                    let clean_name = strip_control_chars(&d.name);
                    let clean_type = strip_control_chars(&d.minor_type);
                    let label = if clean_type.is_empty() {
                        clean_name
                    } else {
                        format!("{clean_name} {clean_type}")
                    };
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

            // USB
            let (pp, orphan_ports) = assign_usb_port_power(&m.usb_power_per_port, &m.usb_devices);
            if m.usb_devices.is_empty() && usb_total_w <= 0.0 && orphan_ports.is_empty() {
                rows.push(TreeRow::info(
                    Some("usb"),
                    Some("peripherals"),
                    &format!("{pc}└─ "),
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
                let usb_has_children = !m.usb_devices.is_empty() || !orphan_ports.is_empty();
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
                        &format!("{pc}└─ "),
                        &usb_label,
                        usb_total_w,
                        usb_total_wh,
                        Style::default(),
                        pin("usb"),
                    )
                    .with_children(usb_has_children),
                );

                if usb_has_children && is_open("usb", collapsed) {
                    let mut children_of: std::collections::HashMap<u32, Vec<usize>> =
                        std::collections::HashMap::new();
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
                            format!("{pc}   "),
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
                        let pwr_str = d.power_ma.map(|p| format!(", {p}mA")).unwrap_or_default();
                        let row_fn = if is_measured {
                            TreeRow::pw
                        } else {
                            TreeRow::pw_max
                        };
                        let has_io = d.bytes_read > 0 || d.bytes_written > 0;
                        let kids = children_of.get(&d.location_id);
                        let dev_has_children = has_io || kids.is_some_and(|k| !k.is_empty());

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
                                pin(key),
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
                                let mut rr = TreeRow::info(
                                    Some(rkey),
                                    Some(key),
                                    &format!("{cont}├─ "),
                                    "Read",
                                    &human_rate(rate_r),
                                    &human_bytes(d.bytes_read as f64),
                                    DATA_STYLE,
                                );
                                rr.pinned = pin(rkey);
                                rows.push(rr);

                                let mut wr = TreeRow::info(
                                    Some(wkey),
                                    Some(key),
                                    &w_pfx,
                                    "Write",
                                    &human_rate(rate_w),
                                    &human_bytes(d.bytes_written as f64),
                                    DATA_STYLE,
                                );
                                wr.pinned = pin(wkey);
                                rows.push(wr);
                            }

                            if let Some(kids) = kids {
                                for (pos, &ci) in kids.iter().enumerate().rev() {
                                    stack.push((ci, key, cont.clone(), kids.len() - 1 - pos));
                                }
                            }
                        }
                    }

                    let orphan_base = format!("{pc}   ");
                    let orphan_style = Style::new().add_modifier(Modifier::ITALIC);
                    for (j, &pi) in orphan_ports.iter().enumerate() {
                        let port = &m.usb_power_per_port[pi];
                        let is_last = j + 1 == orphan_ports.len();
                        let pfx = if is_last {
                            format!("{orphan_base}└─ ")
                        } else {
                            format!("{orphan_base}├─ ")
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
                            pin(key),
                        ));
                    }
                }
            }
        }

        // ── Rest of System (keeps hardware tree additive when PSTR > subsystems)
        if show_rest {
            rows.push(TreeRow::pw_est(
                "rest_of_sys",
                Some("system"),
                t("rest_of_sys"),
                "Rest of System (Board / VRM)",
                rest_w,
                rest_wh,
                DIM,
                pin("rest_of_sys"),
            ));
        }
    }

    // ── Software (standalone collapsible section with Power / Disk / Network modes)
    rows.push(TreeRow::separator());
    let all_sw_energy = (m.all_procs_energy_mj - session.proc_total_baseline).max(0.0);
    let all_sw_disk = m
        .all_procs_disk_bytes
        .saturating_sub(session.proc_disk_total_baseline);
    let all_sw_net = m
        .all_procs_net_bytes
        .saturating_sub(session.proc_net_total_baseline);

    let visible_tree_rows = rows.len();
    let max_chart_h = (term_height.saturating_sub(MIN_TREE_HEIGHT + 1)) as usize;
    let max_charts = (max_chart_h / CHART_HEIGHT as usize).max(1);
    let chart_slots = if pinned.is_empty() {
        1
    } else {
        (pinned.len() + 1).min(max_charts)
    };
    let reserved = visible_tree_rows + 5 + chart_slots * CHART_HEIGHT as usize;
    let proc_limit = ((term_height as usize).saturating_sub(reserved)).max(10);

    session
        .current_by_key
        .insert("software", m.all_procs_power_w as f64);
    session
        .current_by_key
        .insert("software_disk", m.all_procs_disk_bps);
    session
        .current_by_key
        .insert("software_net", m.all_procs_net_bps);

    let hidden_note = if m.unreadable_process_count > 0 {
        format!(", {} sys hidden", m.unreadable_process_count)
    } else {
        String::new()
    };
    let sw_header_label = format!(
        "Software · {} (top {} by {}{})",
        sw_mode.title_tag(),
        proc_limit,
        proc_slice.label_for(sw_mode),
        hidden_note
    );

    let mut sw_row = match sw_mode {
        SoftwareMode::Power => {
            let sw_color = power_color(m.all_procs_power_w);
            let mut r = TreeRow::pw(
                "software",
                None,
                "",
                &sw_header_label,
                m.all_procs_power_w + 0.0,
                all_sw_energy / 3600.0 / 1000.0,
                Style::default().fg(sw_color).add_modifier(Modifier::BOLD),
                pin("software"),
            );
            r.current = fmt_adaptive_power(m.all_procs_power_w);
            r.current_style = Style::default().fg(sw_color);
            r
        }
        SoftwareMode::Disk => {
            session
                .labels
                .insert("software_disk", sw_header_label.clone());
            let mut r = TreeRow::info(
                Some("software"),
                None,
                "",
                &sw_header_label,
                &human_rate(m.all_procs_disk_bps),
                &human_bytes(all_sw_disk as f64),
                DATA_STYLE.add_modifier(Modifier::BOLD),
            );
            r.current_style = DATA_STYLE;
            r.chart_key = Some("software_disk");
            r.pinned = pin("software_disk");
            r
        }
        SoftwareMode::Network => {
            session
                .labels
                .insert("software_net", sw_header_label.clone());
            let mut r = TreeRow::info(
                Some("software"),
                None,
                "",
                &sw_header_label,
                &human_rate(m.all_procs_net_bps),
                &human_bytes(all_sw_net as f64),
                DATA_STYLE.add_modifier(Modifier::BOLD),
            );
            r.current_style = DATA_STYLE;
            r.chart_key = Some("software_net");
            r.pinned = pin("software_net");
            r
        }
    }
    .with_children(true);
    if m.dram_gb > 0 {
        sw_row.mem = format!("{:.0}/{} GB", m.mem_used_gb, m.dram_gb);
    }
    rows.push(sw_row);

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

            struct ProcMetrics<'a> {
                p: &'a ProcessPower,
                adj_mj: f64,
                session_dr: u64,
                session_dw: u64,
                session_rx: u64,
                session_tx: u64,
                disk_bps: f64,
                net_bps: f64,
            }

            let mut display_procs: Vec<ProcMetrics> = procs
                .iter()
                .map(|p| {
                    let base_e = session.proc_baseline.get(&p.pid).copied().unwrap_or(0.0);
                    let base_d = session
                        .proc_base_disk
                        .get(&p.pid)
                        .copied()
                        .unwrap_or((0, 0));
                    let base_n = session.proc_base_net.get(&p.pid).copied().unwrap_or((0, 0));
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
                    ProcMetrics {
                        p,
                        adj_mj: (p.energy_mj - base_e).max(0.0),
                        session_dr: raw_dr.saturating_sub(base_d.0),
                        session_dw: raw_dw.saturating_sub(base_d.1),
                        session_rx: raw_rx.saturating_sub(base_n.0),
                        session_tx: raw_tx.saturating_sub(base_n.1),
                        disk_bps: p.disk_read_bps + p.disk_write_bps,
                        net_bps: p.net_rx_bps + p.net_tx_bps,
                    }
                })
                .filter(|pm| {
                    let (rate, total) = match sw_mode {
                        SoftwareMode::Power => (pm.p.power_w as f64, pm.adj_mj),
                        SoftwareMode::Disk => (pm.disk_bps, (pm.session_dr + pm.session_dw) as f64),
                        SoftwareMode::Network => {
                            (pm.net_bps, (pm.session_rx + pm.session_tx) as f64)
                        }
                    };
                    match proc_slice {
                        ProcessSlice::Cumulative => total > 0.0,
                        ProcessSlice::Power => rate > 0.0 || total > 0.0,
                        ProcessSlice::Memory => pm.p.phys_mem_bytes > 0 || total > 0.0,
                    }
                })
                .collect();

            display_procs.sort_by(|a, b| {
                let (a_rate, a_tot) = match sw_mode {
                    SoftwareMode::Power => (a.p.power_w as f64, a.adj_mj),
                    SoftwareMode::Disk => (a.disk_bps, (a.session_dr + a.session_dw) as f64),
                    SoftwareMode::Network => (a.net_bps, (a.session_rx + a.session_tx) as f64),
                };
                let (b_rate, b_tot) = match sw_mode {
                    SoftwareMode::Power => (b.p.power_w as f64, b.adj_mj),
                    SoftwareMode::Disk => (b.disk_bps, (b.session_dr + b.session_dw) as f64),
                    SoftwareMode::Network => (b.net_bps, (b.session_rx + b.session_tx) as f64),
                };
                match proc_slice {
                    ProcessSlice::Power => b_rate
                        .total_cmp(&a_rate)
                        .then_with(|| b_tot.total_cmp(&a_tot))
                        .then_with(|| a.p.pid.cmp(&b.p.pid)),
                    ProcessSlice::Cumulative => b_tot
                        .total_cmp(&a_tot)
                        .then_with(|| b_rate.total_cmp(&a_rate))
                        .then_with(|| a.p.pid.cmp(&b.p.pid)),
                    ProcessSlice::Memory => {
                        b.p.phys_mem_bytes
                            .cmp(&a.p.phys_mem_bytes)
                            .then_with(|| b_tot.total_cmp(&a_tot))
                            .then_with(|| a.p.pid.cmp(&b.p.pid))
                    }
                }
            });
            display_procs.truncate(proc_limit);

            if display_procs.is_empty() {
                let empty_msg = match sw_mode {
                    SoftwareMode::Power => "(no process energy recorded yet)",
                    SoftwareMode::Disk => "(no process disk I/O in this session)",
                    SoftwareMode::Network => "(no process network I/O in this session)",
                };
                rows.push(TreeRow::info(
                    Some("sw_empty"),
                    Some("software"),
                    "└─ ",
                    empty_msg,
                    "",
                    "",
                    DIM,
                ));
            }

            for (i, pm) in display_procs.iter().enumerate() {
                let p = pm.p;
                let is_last_proc = i + 1 == display_procs.len();
                let pfx = if is_last_proc { "└─ " } else { "├─ " };
                let dead = !p.alive;
                let key = proc_key(&mut session.proc_keys, p.pid);
                if !session.labels.contains_key(key) {
                    collapsed.insert(key);
                }

                let clean_name = strip_control_chars(&p.name);
                let label = if dead {
                    format!("{clean_name} (pid {}) [dead]", p.pid)
                } else {
                    format!("{clean_name} (pid {})", p.pid)
                };

                let dkey = session.proc_sub_key(p.pid, 5);
                let nkey = session.proc_sub_key(p.pid, 6);
                session.current_by_key.insert(key, p.power_w as f64);
                session.current_by_key.insert(dkey, pm.disk_bps);
                session.current_by_key.insert(nkey, pm.net_bps);
                session.labels.insert(dkey, format!("{label} [Disk]"));
                session.labels.insert(nkey, format!("{label} [Net]"));

                let has_disk = pm.session_dr > 0 || pm.session_dw > 0 || pm.disk_bps > 0.0;
                let has_net = pm.session_rx > 0 || pm.session_tx > 0 || pm.net_bps > 0.0;
                let proc_has_children = has_disk || has_net;

                let mut r = match sw_mode {
                    SoftwareMode::Power => {
                        let color = if dead {
                            Color::DarkGray
                        } else if p.pid == self_pid {
                            SELF_PROC_COLOR
                        } else {
                            power_color(p.power_w)
                        };
                        let mut row = TreeRow::pw(
                            key,
                            Some("software"),
                            pfx,
                            &label,
                            p.power_w,
                            pm.adj_mj / 3600.0 / 1000.0,
                            Style::default().fg(color),
                            pin(key),
                        );
                        row.current = fmt_adaptive_power(p.power_w);
                        row.current_style = Style::default().fg(color);
                        row
                    }
                    SoftwareMode::Disk => {
                        let lbl_style = if dead {
                            DIM
                        } else if p.pid == self_pid {
                            Style::default().fg(SELF_PROC_COLOR)
                        } else {
                            DATA_STYLE
                        };
                        let cur_style = if dead { DIM } else { DATA_STYLE };
                        let mut row = TreeRow::info(
                            Some(key),
                            Some("software"),
                            pfx,
                            &label,
                            &human_rate(pm.disk_bps),
                            &human_bytes((pm.session_dr + pm.session_dw) as f64),
                            lbl_style,
                        );
                        row.current_style = cur_style;
                        row.chart_key = Some(dkey);
                        row.pinned = pin(dkey);
                        row
                    }
                    SoftwareMode::Network => {
                        let lbl_style = if dead {
                            DIM
                        } else if p.pid == self_pid {
                            Style::default().fg(SELF_PROC_COLOR)
                        } else {
                            DATA_STYLE
                        };
                        let cur_style = if dead { DIM } else { DATA_STYLE };
                        let mut row = TreeRow::info(
                            Some(key),
                            Some("software"),
                            pfx,
                            &label,
                            &human_rate(pm.net_bps),
                            &human_bytes((pm.session_rx + pm.session_tx) as f64),
                            lbl_style,
                        );
                        row.current_style = cur_style;
                        row.chart_key = Some(nkey);
                        row.pinned = pin(nkey);
                        row
                    }
                }
                .with_children(proc_has_children);

                if !dead {
                    r.mem = human_bytes(p.phys_mem_bytes as f64);
                }
                rows.push(r);

                if proc_has_children && is_open(key, collapsed) {
                    let cont = if is_last_proc { "   " } else { "│  " };
                    if has_disk {
                        let rkey = session.proc_sub_key(p.pid, 1);
                        let wkey = session.proc_sub_key(p.pid, 2);
                        session.current_by_key.insert(rkey, p.disk_read_bps);
                        session.current_by_key.insert(wkey, p.disk_write_bps);
                        session.labels.insert(rkey, format!("{label} Disk Read"));
                        session.labels.insert(wkey, format!("{label} Disk Write"));
                        let mut rr = TreeRow::info(
                            Some(rkey),
                            Some(key),
                            &format!("{cont}├─ "),
                            "Disk Read",
                            &human_rate(p.disk_read_bps),
                            &human_bytes(pm.session_dr as f64),
                            DATA_STYLE,
                        );
                        rr.pinned = pin(rkey);
                        rows.push(rr);

                        let last = if has_net { "├─ " } else { "└─ " };
                        let mut wr = TreeRow::info(
                            Some(wkey),
                            Some(key),
                            &format!("{cont}{last}"),
                            "Disk Write",
                            &human_rate(p.disk_write_bps),
                            &human_bytes(pm.session_dw as f64),
                            DATA_STYLE,
                        );
                        wr.pinned = pin(wkey);
                        rows.push(wr);
                    }
                    if has_net {
                        let rxkey = session.proc_sub_key(p.pid, 3);
                        let txkey = session.proc_sub_key(p.pid, 4);
                        session.current_by_key.insert(rxkey, p.net_rx_bps);
                        session.current_by_key.insert(txkey, p.net_tx_bps);
                        session.labels.insert(rxkey, format!("{label} ↓ Download"));
                        session.labels.insert(txkey, format!("{label} ↑ Upload"));
                        let mut rxr = TreeRow::info(
                            Some(rxkey),
                            Some(key),
                            &format!("{cont}├─ "),
                            "↓ Download",
                            &human_rate(p.net_rx_bps),
                            &human_bytes(pm.session_rx as f64),
                            DATA_STYLE,
                        );
                        rxr.pinned = pin(rxkey);
                        rows.push(rxr);

                        let mut txr = TreeRow::info(
                            Some(txkey),
                            Some(key),
                            &format!("{cont}└─ "),
                            "↑ Upload",
                            &human_rate(p.net_tx_bps),
                            &human_bytes(pm.session_tx as f64),
                            DATA_STYLE,
                        );
                        txr.pinned = pin(txkey);
                        rows.push(txr);
                    }
                }
            }
        }
    }

    rows
}
