use crate::ui::format::*;
use crate::ui::state::{ProcessSlice, SessionState, SoftwareMode};
use crate::ui::tree::TreeRow;
use macpow::types::ThermalPressure;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::Frame;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

pub struct TreeViewport {
    pub data_y: u16,
    pub scroll: usize,
    pub vis_h: usize,
    pub tree_x: u16,
}

pub struct HeaderBadges<'a> {
    pub paused: bool,
    pub quiet: bool,
    pub filter: &'a str,
    pub thermal: ThermalPressure,
}

pub enum FooterPrompt<'a> {
    Normal {
        sma_window: u32,
        interval_ms: u64,
        sw_mode: SoftwareMode,
        proc_slice: ProcessSlice,
        grouped: bool,
        paused: bool,
        toast: Option<&'a str>,
    },
    FilterInput {
        query: &'a str,
    },
    ConfirmKill {
        pid: i32,
        name: &'a str,
    },
}

fn right_str(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) {
    let tw = text.width() as u16;
    let start = if tw >= width { x } else { x + width - tw };
    buf.set_string(start, y, text, style);
}

fn fill_char(buf: &mut Buffer, x_start: u16, x_end: u16, y: u16, ch: char, style: Style) {
    for x in x_start..x_end {
        if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
            cell.set_char(ch).set_style(style);
        }
    }
}

fn set_cell_char(buf: &mut Buffer, x: u16, y: u16, ch: char, fg: Color) {
    if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
        cell.set_char(ch).set_fg(fg);
    }
}

fn draw_bordered_box(
    buf: &mut Buffer,
    area: Rect,
    border_style: Style,
    title: &str,
    title_style: Style,
    bottom_sub: Option<&str>,
) -> Rect {
    if area.width < 2 || area.height < 2 {
        return Rect::default();
    }
    let left = area.x;
    let right = area.right() - 1;
    let top = area.y;
    let bottom = area.bottom() - 1;

    fill_char(buf, left + 1, right, top, '─', border_style);
    fill_char(buf, left + 1, right, bottom, '─', border_style);
    for y in (top + 1)..bottom {
        if let Some(c) = buf.cell_mut(Position::new(left, y)) {
            c.set_char('│').set_style(border_style);
        }
        if let Some(c) = buf.cell_mut(Position::new(right, y)) {
            c.set_char('│').set_style(border_style);
        }
    }
    if let Some(c) = buf.cell_mut(Position::new(left, top)) {
        c.set_char('┌').set_style(border_style);
    }
    if let Some(c) = buf.cell_mut(Position::new(right, top)) {
        c.set_char('┐').set_style(border_style);
    }
    if let Some(c) = buf.cell_mut(Position::new(left, bottom)) {
        c.set_char('└').set_style(border_style);
    }
    if let Some(c) = buf.cell_mut(Position::new(right, bottom)) {
        c.set_char('┘').set_style(border_style);
    }

    if !title.is_empty() && area.width > 2 {
        let max_title_w = (area.width - 2) as usize;
        let clean = strip_control_chars(title);
        let clipped = truncate_str(&clean, max_title_w);
        buf.set_string(left + 1, top, &clipped, title_style);
    }

    if let Some(sub) = bottom_sub {
        if !sub.is_empty() && area.width > 6 {
            let max_sub_w = (area.width - 4) as usize;
            let clean = strip_control_chars(sub);
            let formatted = format!(" {clean} ");
            let clipped = truncate_str(&formatted, max_sub_w);
            buf.set_string(left + 2, bottom, &clipped, DIM);
        }
    }

    Rect::new(left + 1, top + 1, area.width - 2, area.height - 2)
}

pub fn scroll_offset(cursor: usize, vis_h: usize, total: usize) -> usize {
    if cursor < vis_h / 3 {
        0
    } else if cursor > total.saturating_sub(vis_h * 2 / 3) {
        total.saturating_sub(vis_h)
    } else {
        cursor.saturating_sub(vis_h / 3)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_tree_buf(
    f: &mut Frame,
    area: Rect,
    rows: &[TreeRow],
    cursor: usize,
    collapsed: &HashSet<&'static str>,
    session: &SessionState,
    badges: &HeaderBadges<'_>,
) -> TreeViewport {
    let elapsed = fmt_elapsed(session.started_at.elapsed());
    let mut tags = String::new();
    if badges.paused {
        tags.push_str(" · [PAUSED]");
    }
    if badges.quiet {
        tags.push_str(" · [quiet]");
    }
    if !badges.filter.is_empty() {
        tags.push_str(&format!(" · [/{}]", badges.filter));
    }
    if let Some(tp) = badges.thermal.label() {
        tags.push_str(&format!(" · [{tp}]"));
    }
    let title = format!(
        " Power Tree ({}/{}) · {}{} ",
        cursor + 1,
        rows.len(),
        elapsed,
        tags
    );
    let title_style = if badges.paused {
        Style::default().fg(Color::Yellow)
    } else if badges.thermal != ThermalPressure::Nominal {
        Style::default().fg(Color::Rgb(255, 140, 0))
    } else {
        Style::default()
    };

    let buf = f.buffer_mut();
    let inner = draw_bordered_box(buf, area, Style::default(), &title, title_style, None);

    let pin_w: u16 = 2;
    let tree_x = inner.x + pin_w;
    if inner.width < 20 || inner.height < 3 {
        return TreeViewport {
            data_y: inner.y + 1,
            scroll: 0,
            vis_h: 0,
            tree_x,
        };
    }
    let hdr_y = inner.y;
    let right = inner.right();
    let spark_gap: u16 = if inner.width > 96 { 1 } else { 0 };
    let spark_w = if inner.width > 96 {
        (inner.width - 96 - 1).min(60)
    } else {
        0
    };
    let tot_x = right
        .saturating_sub(COL_TOT)
        .saturating_sub(spark_w)
        .saturating_sub(spark_gap);
    let cur_x = tot_x.saturating_sub(COL_CUR);
    let mem_x = cur_x.saturating_sub(COL_MEM);
    let tmp_x = mem_x.saturating_sub(COL_TEMP);
    let frq_x = tmp_x.saturating_sub(COL_FREQ);
    let spark_x = right.saturating_sub(spark_w);

    buf.set_string(inner.x + 2, hdr_y, "Component", BOLD);
    right_str(buf, frq_x, hdr_y, COL_FREQ, "Freq", BOLD);
    right_str(buf, tmp_x, hdr_y, COL_TEMP, "Temp", BOLD);
    right_str(buf, mem_x, hdr_y, COL_MEM, "Mem", BOLD);
    right_str(buf, cur_x, hdr_y, COL_CUR, "Power", BOLD);
    right_str(buf, tot_x, hdr_y, COL_TOT, "Cumulative", BOLD);
    if spark_w > 0 {
        right_str(buf, spark_x, hdr_y, spark_w, "History", BOLD);
    }

    let data_y = hdr_y + 1;
    let vis_h = inner.height.saturating_sub(1) as usize;
    let total = rows.len();
    let scroll = scroll_offset(cursor, vis_h, total);

    for (vi, row) in rows.iter().skip(scroll).take(vis_h).enumerate() {
        let y = data_y + vi as u16;
        let abs_idx = scroll + vi;

        if row.is_sep {
            fill_char(buf, inner.x, inner.right(), y, '─', TREE_STYLE);
            continue;
        }

        if row.pinned {
            buf.set_string(inner.x, y, PIN_MARKER, Style::default().fg(Color::Cyan));
        }

        buf.set_string(tree_x, y, &row.prefix, TREE_STYLE);

        let label_x = tree_x + row.prefix.width() as u16;
        let indicator = if row.has_children {
            if row.key.is_some_and(|k| collapsed.contains(k)) {
                "▸ "
            } else {
                "▾ "
            }
        } else {
            ""
        };

        let right_col_x = if !row.freq.is_empty() {
            frq_x
        } else if !row.temp.is_empty() {
            tmp_x
        } else if !row.mem.is_empty() {
            mem_x
        } else if !row.current.is_empty() {
            cur_x
        } else if !row.total.is_empty() {
            tot_x
        } else {
            right.saturating_sub(spark_w).saturating_sub(spark_gap)
        };
        let max_label_w = right_col_x.saturating_sub(label_x.saturating_add(1)) as usize;

        if row.has_children {
            buf.set_string(label_x, y, indicator, TREE_STYLE);
            let lbl_start = label_x + indicator.width() as u16;
            let lbl_text = truncate_str(&row.label, max_label_w.saturating_sub(indicator.width()));
            buf.set_string(lbl_start, y, &lbl_text, row.label_style);
        } else {
            let truncated = truncate_str(&row.label, max_label_w);
            buf.set_string(label_x, y, &truncated, row.label_style);
        }

        if !row.freq.is_empty() {
            right_str(buf, frq_x, y, COL_FREQ, &row.freq, DIM);
        }
        if !row.temp.is_empty() {
            right_str(buf, tmp_x, y, COL_TEMP, &row.temp, DIM);
        }
        if !row.mem.is_empty() {
            right_str(buf, mem_x, y, COL_MEM, &row.mem, DIM);
        }
        if !row.current.is_empty() {
            right_str(buf, cur_x, y, COL_CUR, &row.current, row.current_style);
        }
        if !row.total.is_empty() {
            right_str(buf, tot_x, y, COL_TOT, &row.total, DIM);
        }

        if spark_w > 0 {
            if let Some(key) = row.chart_key.or(row.key) {
                if let Some(hist) = session.history.get(key) {
                    let w = spark_w as usize;
                    let skip = hist.len().saturating_sub(w);
                    let vis_len = hist.len() - skip;
                    let vis_max = hist
                        .iter()
                        .skip(skip)
                        .copied()
                        .fold(0.0f64, f64::max)
                        .max(1e-6);
                    let kind = chart_kind_of(key);
                    for (ci, &val) in hist.iter().skip(skip).enumerate() {
                        let x = spark_x + (w - vis_len + ci) as u16;
                        let level = (val / vis_max * 7.0).round() as usize;
                        let ch = SPARK_CHARS[level.min(7)];
                        let color = match kind {
                            ChartKind::BytesRate => Color::Rgb(80, 140, 255),
                            ChartKind::WakeupsRate => WAKEUP_COLOR,
                            ChartKind::Power => power_color(val as f32),
                        };
                        set_cell_char(buf, x, y, ch, color);
                    }
                }
            }
        }

        if abs_idx == cursor {
            for cx in inner.x..inner.right() {
                if let Some(cell) = buf.cell_mut(Position::new(cx, y)) {
                    cell.set_bg(CURSOR_BG);
                }
            }
        }
    }

    TreeViewport {
        data_y,
        scroll,
        vis_h,
        tree_x,
    }
}

pub fn draw_charts(
    f: &mut Frame,
    area: Rect,
    keys: &[&'static str],
    pinned: &[&'static str],
    session: &SessionState,
) {
    if keys.is_empty() || area.height == 0 {
        return;
    }

    let max_slots = (area.height / CHART_HEIGHT).max(1) as usize;
    let shown_keys = &keys[..keys.len().min(max_slots)];

    for (i, &key) in shown_keys.iter().enumerate() {
        let y_offset = (i as u16).saturating_mul(CHART_HEIGHT);
        if y_offset >= area.height {
            break;
        }
        let slot_h = CHART_HEIGHT.min(area.height - y_offset);
        let chart_area = Rect::new(area.x, area.y + y_offset, area.width, slot_h);
        let axis_w = chart_area.width.min(6);
        let axis_area = Rect::new(chart_area.x, chart_area.y, axis_w, chart_area.height);
        let plot_area = Rect::new(
            chart_area.x + axis_w,
            chart_area.y,
            chart_area.width - axis_w,
            chart_area.height,
        );

        let data = session.history.get(key);
        let current = session
            .current_by_key
            .get(key)
            .copied()
            .or_else(|| data.and_then(|b| b.back().copied()))
            .unwrap_or(0.0);

        let is_pinned = pinned.contains(&key);
        let title_style = if is_pinned {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default().fg(Color::Reset)
        };
        let pin_icon = if is_pinned { " [pinned]" } else { "" };

        let vis_w = plot_area.width.saturating_sub(2) as usize;
        let (skip, vis_len, vis_max) = match data {
            Some(b) => {
                let s = b.len().saturating_sub(vis_w);
                let mx = b.iter().skip(s).copied().fold(0.0f64, f64::max);
                (s, b.len() - s, mx)
            }
            None => (0, 0, 0.0),
        };
        let scale_max = nice_scale(vis_max);
        let kind = chart_kind_of(key);

        let scale_h = axis_area.height;
        let fmt_axis = |v: f64| -> String {
            match kind {
                ChartKind::BytesRate => human_rate(v),
                ChartKind::WakeupsRate => fmt_axis_wakeups(v),
                ChartKind::Power => fmt_axis_power(v),
            }
        };
        let buf = f.buffer_mut();
        if axis_area.width > 0 && scale_h > 0 {
            let max_w = axis_area.width as usize;
            let mut put_axis = |row: u16, val: f64| {
                let s = fmt_axis(val);
                let clipped = truncate_str(&s, max_w);
                buf.set_string(axis_area.x, axis_area.y + row, &clipped, DIM);
            };
            put_axis(0, scale_max);
            if scale_h >= 3 {
                put_axis(scale_h / 2, scale_max / 2.0);
            }
            if scale_h >= 2 {
                put_axis(scale_h - 1, 0.0);
            }
        }

        let title_value = match kind {
            ChartKind::BytesRate => human_rate(current),
            ChartKind::WakeupsRate => fmt_wakeups_rate(current),
            ChartKind::Power => {
                if current.abs() < 0.1 && current.abs() > 0.0 {
                    format!("{:.1} mW", current * 1000.0)
                } else {
                    format!("{:.3} W", current)
                }
            }
        };
        let title = format!(
            " {} — {}{}",
            session.labels.get(key).map(String::as_str).unwrap_or(key),
            title_value,
            pin_icon
        );
        let inspector = session.inspector_by_key.get(key).map(String::as_str);
        let chart_inner = draw_bordered_box(buf, plot_area, DIM, &title, title_style, inspector);

        if chart_inner.width == 0 || chart_inner.height == 0 || scale_max <= 0.0 {
            continue;
        }

        let Some(hist) = data else {
            continue;
        };
        let inner_h = chart_inner.height as usize;
        let max_eighths = inner_h * 8;
        let bottom_y = chart_inner.y + chart_inner.height - 1;

        for (ci, &val) in hist.iter().skip(skip).enumerate() {
            let x = chart_inner.x + (vis_w.saturating_sub(vis_len) + ci) as u16;
            if x >= chart_inner.right() {
                continue;
            }
            let color = match kind {
                ChartKind::BytesRate => Color::Rgb(80, 140, 255),
                ChartKind::WakeupsRate => WAKEUP_COLOR,
                ChartKind::Power => power_color(val as f32),
            };
            let bar_eighths =
                ((val / scale_max * max_eighths as f64).round() as usize).min(max_eighths);
            let full_rows = bar_eighths / 8;
            let remainder = bar_eighths % 8;

            for row in 0..full_rows {
                let y = bottom_y.saturating_sub(row as u16);
                if y >= chart_inner.y {
                    set_cell_char(buf, x, y, '█', color);
                }
            }
            if remainder > 0 {
                let y = bottom_y.saturating_sub(full_rows as u16);
                if y >= chart_inner.y {
                    set_cell_char(buf, x, y, BAR_EIGHTHS[remainder], color);
                }
            }
        }
    }
}

pub fn draw_footer(f: &mut Frame, area: Rect, prompt: &FooterPrompt<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let buf = f.buffer_mut();
    let right = area.right();
    let key_style = Style::default().fg(Color::Yellow);
    let plain = Style::default();

    let put_segments = |buf: &mut Buffer, segs: &[(&str, Style)]| {
        let mut x = area.x;
        for &(text, style) in segs {
            if x >= right {
                break;
            }
            let rem = (right - x) as usize;
            let clipped = truncate_str(text, rem);
            let w = clipped.width() as u16;
            buf.set_string(x, area.y, &clipped, style);
            x = x.saturating_add(w);
        }
    };

    match prompt {
        FooterPrompt::FilterInput { query } => {
            let q = format!("{query}█");
            put_segments(
                buf,
                &[
                    (" /", key_style),
                    (" filter: ", plain),
                    (&q, BOLD),
                    ("   (Enter keep · Esc clear)", DIM),
                ],
            );
        }
        FooterPrompt::ConfirmKill { pid, name } => {
            let msg = format!(" Send SIGTERM to {name} (pid {pid})? ");
            put_segments(
                buf,
                &[
                    (&msg, Style::default().fg(Color::Rgb(255, 140, 0))),
                    ("[y]", key_style),
                    (" confirm  ", plain),
                    ("[any key]", DIM),
                    (" cancel", DIM),
                ],
            );
        }
        FooterPrompt::Normal {
            sma_window,
            interval_ms,
            sw_mode,
            proc_slice,
            grouped,
            paused,
            toast,
        } => {
            if let Some(msg) = toast {
                put_segments(
                    buf,
                    &[
                        (" ✓ ", Style::default().fg(LOW_POWER_GREEN)),
                        (msg, BOLD),
                        ("   (? help · q quit)", DIM),
                    ],
                );
                return;
            }
            let mode_lbl = format!(" sw:{}  ", sw_mode.short_label());
            let sort_lbl = format!(" sort:{}  ", proc_slice.label_for(*sw_mode));
            let grp_lbl = if *grouped { " grp  " } else { " pids  " };
            let pause_lbl = if *paused { " resume  " } else { " pause  " };
            let avg_int = if *sma_window > 0 {
                format!(" avg:{sma_window}s/{interval_ms}ms    ")
            } else {
                format!(" {interval_ms}ms    ")
            };

            put_segments(
                buf,
                &[
                    (" ?", key_style),
                    (" help  ", plain),
                    ("q", key_style),
                    (" quit  ", plain),
                    ("p", key_style),
                    (pause_lbl, plain),
                    ("r", key_style),
                    (" reset  ", plain),
                    ("m", key_style),
                    (&mode_lbl, plain),
                    ("s", key_style),
                    (&sort_lbl, plain),
                    ("g", key_style),
                    (grp_lbl, plain),
                    ("/", key_style),
                    (" find  ", plain),
                    ("a/i", key_style),
                    (&avg_int, plain),
                    ("■", Style::default().fg(LOW_POWER_GREEN)),
                    ("<1W ", plain),
                    ("■", Style::default().fg(Color::Rgb(220, 180, 0))),
                    ("<5W ", plain),
                    ("■", Style::default().fg(Color::Rgb(255, 140, 0))),
                    ("<10W ", plain),
                    ("■", Style::default().fg(Color::Rgb(255, 50, 50))),
                    ("≥10W", plain),
                ],
            );
        }
    }
}

pub fn draw_help_overlay(f: &mut Frame, area: Rect) {
    let w = 88u16.min(area.width.saturating_sub(2));
    let h = 23u16.min(area.height.saturating_sub(2));
    if w < 36 || h < 10 {
        return;
    }
    let ox = area.x + (area.width - w) / 2;
    let oy = area.y + (area.height - h) / 2;
    let popup = Rect::new(ox, oy, w, h);

    let buf = f.buffer_mut();
    for y in popup.y..popup.bottom() {
        for x in popup.x..popup.right() {
            if let Some(c) = buf.cell_mut(Position::new(x, y)) {
                c.set_char(' ')
                    .set_style(Style::default().bg(Color::Rgb(22, 24, 30)));
            }
        }
    }

    let inner = draw_bordered_box(
        buf,
        popup,
        Style::default().fg(Color::Cyan).bg(Color::Rgb(22, 24, 30)),
        " macpow — Controls & Epistemic Legend ",
        BOLD.fg(Color::Cyan).bg(Color::Rgb(22, 24, 30)),
        Some("Press ? or Esc to close"),
    );

    let bg = Style::default().bg(Color::Rgb(22, 24, 30));
    let kst = Style::default()
        .fg(Color::Yellow)
        .bg(Color::Rgb(22, 24, 30));
    let hst = BOLD.bg(Color::Rgb(22, 24, 30));
    let dst = Style::default().fg(Color::Gray).bg(Color::Rgb(22, 24, 30));

    let left_rows: &[(&str, &str)] = &[
        ("Navigation & Tree", ""),
        ("↑/↓  j/k", "Move cursor (PgUp/PgDn/Home/End)"),
        ("←/→  h/l/Enter", "Fold/unfold or jump parent/child"),
        ("+ / -", "Expand all / Collapse all"),
        ("Space", "Pin/unpin chart for current mode"),
        ("", ""),
        ("Slices & Filters", ""),
        ("Tab / m", "Software: Power → Disk → Net → Wake"),
        ("s", "Sort: total → rate/power → mem"),
        ("g", "Toggle App grouping vs flat PIDs"),
        ("z", "Quiet mode (hide idle <10 mW rows)"),
        ("/", "Filter Software by name or PID"),
        ("", ""),
        ("Session & Actions", ""),
        ("p", "Pause / resume live screen"),
        ("r", "Reset totals, timer, and min/max"),
        ("y", "Copy session report to clipboard"),
        ("x", "Send SIGTERM to selected process"),
        ("a  /  i", "Cycle SMA (0/5/10s) / redraw rate"),
    ];

    let right_rows: &[(&str, &str)] = &[
        ("Provenance & Symbols", ""),
        ("0.123 W", "Direct hardware rail / counter"),
        ("≈0.123 W", "Physical model estimate"),
        ("≤0.123 W", "USB descriptor upper bound"),
        ("n/a", "Gated rail without fallback"),
        ("37°C / ~37°C", "Fresh vs cached sensor reading"),
        ("[no-sleep]", "Holds macOS sleep/display lock"),
        ("[dead]", "Exited <30s ago (totals kept)"),
        ("", ""),
        ("System Signals", ""),
        ("· 52%", "Subsystem share of System watts"),
        ("swap / Warn", "VM swap rate / memory pressure"),
        ("Thermal: *", "OS thermal throttling pressure"),
        ("MIE %", "Panel backlight energy throttle"),
        ("", ""),
        ("Layouts", ""),
        ("EN / RU", "Shortcuts work in Latin & Cyrillic"),
    ];

    let mid_w = (inner.width / 2).max(20);
    for (idx, &(k, desc)) in left_rows.iter().enumerate() {
        let y = inner.y + idx as u16;
        if y >= inner.bottom() {
            break;
        }
        if desc.is_empty() && !k.is_empty() {
            buf.set_string(inner.x + 1, y, truncate_str(k, mid_w as usize - 2), hst);
        } else if !k.is_empty() {
            buf.set_string(inner.x + 1, y, k, kst);
            let dx = inner.x + 16;
            if dx < inner.x + mid_w {
                let max_d = (inner.x + mid_w - dx) as usize;
                buf.set_string(dx, y, truncate_str(desc, max_d), dst);
            }
        }
    }

    let rx = inner.x + mid_w + 1;
    if rx + 16 < inner.right() {
        for (idx, &(k, desc)) in right_rows.iter().enumerate() {
            let y = inner.y + idx as u16;
            if y >= inner.bottom() {
                break;
            }
            if desc.is_empty() && !k.is_empty() {
                let max_h = (inner.right() - rx) as usize;
                buf.set_string(rx, y, truncate_str(k, max_h), hst);
            } else if !k.is_empty() {
                buf.set_string(rx, y, k, bg.fg(Color::Cyan));
                let dx = rx + 13;
                if dx < inner.right() {
                    let max_d = (inner.right() - dx) as usize;
                    buf.set_string(dx, y, truncate_str(desc, max_d), dst);
                }
            }
        }
    }
}
