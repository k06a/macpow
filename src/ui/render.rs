use crate::ui::format::*;
use crate::ui::state::{ProcessSlice, SessionState, SoftwareMode};
use crate::ui::tree::TreeRow;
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

/// Draws a single-line Unicode border box (`┌─┐│└─┘`) and optional top-left
/// title directly into `Buffer`, returning the inner `Rect` without pulling in
/// `ratatui::widgets::Block` or `ratatui::text::Line` / `unicode-segmentation`.
fn draw_bordered_box(
    buf: &mut Buffer,
    area: Rect,
    border_style: Style,
    title: &str,
    title_style: Style,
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
) -> TreeViewport {
    let elapsed = fmt_elapsed(session.started_at.elapsed());
    let title = format!(" Power Tree ({}/{}) · {} ", cursor + 1, rows.len(), elapsed);
    let buf = f.buffer_mut();
    let inner = draw_bordered_box(buf, area, Style::default(), &title, Style::default());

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

        // Truncate label cleanly with `…` before the first occupied column on
        // this row so `Freq`, `Temp`, and `Mem` never chop words mid-character.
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

        // Zero-allocation inline sparkline column (uses mode-specific chart_key)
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
                    let is_data = is_data_rate_key(key);
                    for (ci, &val) in hist.iter().skip(skip).enumerate() {
                        let x = spark_x + (w - vis_len + ci) as u16;
                        let level = (val / vis_max * 7.0).round() as usize;
                        let ch = SPARK_CHARS[level.min(7)];
                        let color = if is_data {
                            Color::Rgb(80, 140, 255)
                        } else {
                            power_color(val as f32)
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
        let is_data = is_data_rate_key(key);

        let scale_h = axis_area.height;
        let fmt_axis = |v: f64| -> String {
            if is_data {
                human_rate(v)
            } else {
                fmt_axis_power(v)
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

        let title_value = if is_data {
            human_rate(current)
        } else if current.abs() < 0.1 && current.abs() > 0.0 {
            format!("{:.1} mW", current * 1000.0)
        } else {
            format!("{:.3} W", current)
        };
        let title = format!(
            " {} — {}{}",
            session.labels.get(key).map(String::as_str).unwrap_or(key),
            title_value,
            pin_icon
        );
        let chart_inner = draw_bordered_box(buf, plot_area, DIM, &title, title_style);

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
            let color = if is_data {
                Color::Rgb(80, 140, 255)
            } else {
                power_color(val as f32)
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

pub fn draw_footer(
    f: &mut Frame,
    area: Rect,
    sma_window: u32,
    interval_ms: u64,
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let key_style = Style::default().fg(Color::Yellow);
    let plain = Style::default();
    let mode_lbl = format!(" sw:{}  ", sw_mode.short_label());
    let sort_lbl = format!(" sort:{}  ", proc_slice.label_for(sw_mode));
    let avg_lbl = format!(" avg:{sma_window}s  ");
    let int_lbl = format!(" {interval_ms}ms  ");

    let segments: [(&str, Style); 24] = [
        (" q", key_style),
        (" quit  ", plain),
        ("r", key_style),
        (" reset  ", plain),
        ("m/tab", key_style),
        (&mode_lbl, plain),
        ("s", key_style),
        (&sort_lbl, plain),
        ("a", key_style),
        (&avg_lbl, plain),
        ("i", key_style),
        (&int_lbl, plain),
        ("↑↓←→/hjkl", key_style),
        (" tree  ", plain),
        ("space", key_style),
        (" pin    ", plain),
        ("■", Style::default().fg(LOW_POWER_GREEN)),
        ("<1W ", plain),
        ("■", Style::default().fg(Color::Rgb(220, 180, 0))),
        ("<5W ", plain),
        ("■", Style::default().fg(Color::Rgb(255, 140, 0))),
        ("<10W ", plain),
        ("■", Style::default().fg(Color::Rgb(255, 50, 50))),
        ("≥10W", plain),
    ];

    let buf = f.buffer_mut();
    let right = area.right();
    let mut x = area.x;
    for (text, style) in segments {
        if x >= right {
            break;
        }
        let rem = (right - x) as usize;
        let clipped = truncate_str(text, rem);
        let w = clipped.width() as u16;
        buf.set_string(x, area.y, &clipped, style);
        x = x.saturating_add(w);
    }
}
