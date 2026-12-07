use crate::types::ThermalPressure;
use crate::ui::explain::{Doc, Explanation, Fact};
use crate::ui::format::*;
use crate::ui::state::{ProcessSlice, SessionState, SoftwareMode};
use crate::ui::tree::{SectionKind, TreeRow};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

pub struct TreeViewport {
    pub data_y: u16,
    pub scroll: usize,
    pub vis_h: usize,
    pub tree_x: u16,
    pub sticky_top_row: Option<usize>,
    pub sw_tab_hits: Vec<(u16, u16, u16, SoftwareMode)>,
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

const MATCH_HL_STYLE: Style = Style::new()
    .fg(Color::Black)
    .bg(Color::Rgb(255, 210, 60))
    .add_modifier(Modifier::BOLD);

fn draw_highlighted_str(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    text: &str,
    base_style: Style,
    needle_lower: &str,
) {
    if needle_lower.is_empty() {
        buf.set_string(x, y, text, base_style);
        return;
    }
    let needle_chars: Vec<char> = needle_lower.chars().collect();
    if needle_chars.is_empty() {
        buf.set_string(x, y, text, base_style);
        return;
    }
    let text_chars: Vec<(usize, char)> = text.char_indices().collect();
    let nlen = needle_chars.len();
    if text_chars.len() < nlen {
        buf.set_string(x, y, text, base_style);
        return;
    }

    let mut byte_cursor = 0usize;
    let mut i = 0usize;
    while i + nlen <= text_chars.len() {
        let matched = (0..nlen).all(|k| {
            let mut lc = text_chars[i + k].1.to_lowercase();
            lc.next() == Some(needle_chars[k]) && lc.next().is_none()
        });
        if matched {
            let match_start = text_chars[i].0;
            let match_end = if i + nlen < text_chars.len() {
                text_chars[i + nlen].0
            } else {
                text.len()
            };
            if match_start > byte_cursor {
                let pre = &text[byte_cursor..match_start];
                buf.set_string(x, y, pre, base_style);
                x += pre.width() as u16;
            }
            let hit = &text[match_start..match_end];
            buf.set_string(x, y, hit, MATCH_HL_STYLE);
            x += hit.width() as u16;
            byte_cursor = match_end;
            i += nlen;
        } else {
            i += 1;
        }
    }
    if byte_cursor < text.len() {
        buf.set_string(x, y, &text[byte_cursor..], base_style);
    }
}

const WINDOW_BADGE_STYLE: Style = Style::new().fg(Color::Rgb(110, 195, 255));

/// Clamps `prev_scroll` so `cursor` remains visible without forced re-centering jumps:
/// - When `preserve_scroll` is `true` (mouse clicks on visible rows, idle redraws, wheel):
///   `prev_scroll` is kept untouched whenever `cursor` already lies inside `[prev_scroll, prev_scroll + vis_h)`.
/// - When `preserve_scroll` is `false` (keyboard cursor navigation):
///   gently nudges scroll only when `cursor` enters the 2-row top/bottom edge margin.
pub fn clamp_scroll(
    prev_scroll: usize,
    cursor: usize,
    vis_h: usize,
    rows: &[TreeRow],
    preserve_scroll: bool,
) -> usize {
    let total = rows.len();
    if vis_h == 0 || total <= vis_h {
        return 0;
    }
    let max_scroll = total - vis_h;
    let mut scroll = prev_scroll.min(max_scroll);
    let margin = if preserve_scroll {
        0
    } else {
        2.min((vis_h - 1) / 2)
    };
    if cursor + margin >= scroll + vis_h {
        scroll = (cursor + margin + 1).saturating_sub(vis_h);
    }
    // When `scroll > 0` and `rows[scroll]` is NOT itself a section header, `vi = 0`
    // is occupied by the single active sticky section header (`rows[..scroll]`), so
    // `rows[scroll]` would be covered unless `cursor >= scroll + 1` (or `cursor` IS
    // that sticky header itself).
    let sticky_hdr = if scroll > 0 && rows.get(scroll).is_some_and(|r| r.section.is_none()) {
        rows[..scroll].iter().rposition(|r| r.section.is_some())
    } else {
        None
    };
    if Some(cursor) != sticky_hdr {
        let top_pad = usize::from(sticky_hdr.is_some());
        if cursor < scroll + top_pad + margin {
            scroll = cursor.saturating_sub(top_pad + margin);
            if scroll == 1 && rows.first().is_some_and(|r| r.section.is_some()) {
                scroll = 0;
            }
        }
    }
    scroll.min(max_scroll)
}

pub struct TreeRenderView<'a> {
    pub rows: &'a [TreeRow],
    pub cursor: usize,
    pub prev_scroll: usize,
    pub preserve_scroll: bool,
    pub collapsed: &'a HashSet<&'static str>,
    pub session: &'a SessionState,
    pub badges: &'a HeaderBadges<'a>,
}

pub fn draw_tree_buf(f: &mut Frame, area: Rect, view: &TreeRenderView<'_>) -> TreeViewport {
    let rows = view.rows;
    let cursor = view.cursor;
    let prev_scroll = view.prev_scroll;
    let preserve_scroll = view.preserve_scroll;
    let collapsed = view.collapsed;
    let session = view.session;
    let badges = view.badges;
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
        " macpow ({}/{}) · {}{} ",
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
    if inner.width < 24 || inner.height < 2 {
        return TreeViewport {
            data_y: inner.y,
            scroll: 0,
            vis_h: 0,
            tree_x,
            sticky_top_row: None,
            sw_tab_hits: Vec::new(),
        };
    }
    let right = inner.right();
    const MIN_TABLE_W: u16 = 95;
    let spark_gap: u16 = if inner.width > MIN_TABLE_W { 1 } else { 0 };
    let spark_w = if inner.width > MIN_TABLE_W {
        (inner.width - MIN_TABLE_W - 1).min(60)
    } else {
        0
    };
    let spark_x = right.saturating_sub(spark_w);
    let pct_x = right
        .saturating_sub(spark_w)
        .saturating_sub(spark_gap)
        .saturating_sub(COL_PCT);
    let tot_x = pct_x.saturating_sub(1).saturating_sub(COL_TOT);
    let cur_x = tot_x.saturating_sub(COL_CUR);
    let tmp_x = cur_x.saturating_sub(COL_TEMP);
    let frq_x = tmp_x.saturating_sub(COL_FREQ);

    let data_y = inner.y;
    let vis_h = inner.height as usize;
    let scroll = clamp_scroll(prev_scroll, cursor, vis_h, rows, preserve_scroll);
    let sticky_top_row = if scroll > 0 && rows.get(scroll).is_some_and(|r| r.section.is_none()) {
        rows[..scroll].iter().rposition(|r| r.section.is_some())
    } else {
        None
    };
    let mut sw_tab_hits: Vec<(u16, u16, u16, SoftwareMode)> = Vec::new();
    let rule_style = Style::default().fg(Color::Rgb(60, 64, 74));
    let filter_needle = badges.filter.trim().to_lowercase();
    let mut in_software_section = rows[..scroll.min(rows.len())]
        .iter()
        .rev()
        .find_map(|r| r.section)
        .is_some_and(|s| matches!(s, SectionKind::Software(_)));

    for vi in 0..vis_h.min(rows.len().saturating_sub(scroll)) {
        let y = data_y + vi as u16;
        let abs_idx = if vi == 0 {
            sticky_top_row.unwrap_or(scroll)
        } else {
            scroll + vi
        };
        let row = &rows[abs_idx];

        if let Some(sec) = row.section {
            in_software_section = matches!(sec, SectionKind::Software(_));
            let is_selected = abs_idx == cursor;
            fill_char(buf, inner.x, right, y, '─', rule_style);
            let hdr_col = |buf: &mut Buffer, x: u16, w: u16, txt: &str| {
                right_str(buf, x, y, w, txt, BOLD);
                if x + w < right {
                    buf.set_string(x + w, y, " ", rule_style);
                }
            };
            match sec {
                SectionKind::Supply => {
                    buf.set_string(tree_x, y, " Power Supply ", BOLD);
                    hdr_col(buf, tmp_x, COL_TEMP, " Temp");
                    hdr_col(buf, cur_x, COL_CUR, " Power");
                    hdr_col(buf, tot_x, COL_TOT, " Energy");
                }
                SectionKind::Hardware => {
                    buf.set_string(tree_x, y, " Hardware ", BOLD);
                    hdr_col(buf, frq_x, COL_FREQ, " Freq");
                    hdr_col(buf, tmp_x, COL_TEMP, " Temp");
                    hdr_col(buf, cur_x, COL_CUR, " Power");
                    hdr_col(buf, tot_x, COL_TOT, " Energy");
                }
                SectionKind::Software(active) => {
                    let hdr_st = if is_selected {
                        BOLD.fg(Color::Cyan)
                    } else {
                        BOLD
                    };
                    let hdr_lbl = " Software [";
                    buf.set_string(tree_x, y, hdr_lbl, hdr_st);
                    let tabs_x = tree_x + hdr_lbl.width() as u16;
                    let mut tx = tabs_x;
                    let tabs_max_x = cur_x.saturating_sub(1);
                    // The strip is laid out before anything is drawn: all
                    // five tabs in the widest form that fits, with room for
                    // the closing bracket.
                    let avail = tabs_max_x.saturating_sub(tabs_x).saturating_sub(2);
                    let strip = TabStrip::fitting(avail, active);
                    for (ti, tab_txt) in strip.texts(active).into_iter().enumerate() {
                        let mode = SoftwareMode::ALL[ti];
                        let Some(tab_txt) = tab_txt else {
                            continue;
                        };
                        if tx > tabs_x {
                            buf.set_string(tx, y, "|", DIM);
                            tx += 1;
                        }
                        let is_active = mode == active;
                        let tw = tab_txt.width() as u16;
                        let st = if is_active {
                            Style::default()
                                .fg(Color::Black)
                                .bg(Color::Cyan)
                                .add_modifier(Modifier::BOLD)
                        } else if is_selected {
                            Style::default().fg(Color::White)
                        } else {
                            Style::default().fg(Color::Gray)
                        };
                        buf.set_string(tx, y, &tab_txt, st);
                        sw_tab_hits.push((y, tx, tx + tw, mode));
                        tx += tw;
                    }
                    if tx + 2 <= tabs_max_x {
                        buf.set_string(tx, y, "] ", hdr_st);
                    }
                    let (c1, c2) = active.column_headers();
                    hdr_col(buf, cur_x, COL_CUR, &format!(" {c1}"));
                    hdr_col(buf, tot_x, COL_TOT, &format!(" {c2}"));
                }
            }
            hdr_col(buf, pct_x, COL_PCT, " %");
            if spark_w >= 8 {
                right_str(buf, spark_x, y, spark_w, " History", BOLD);
            }
            if is_selected {
                for cx in inner.x..right {
                    if let Some(cell) = buf.cell_mut(Position::new(cx, y)) {
                        if cell.bg == Color::Reset {
                            cell.set_bg(CURSOR_BG);
                        }
                    }
                }
            }
            continue;
        }

        if row.is_sep {
            fill_char(buf, inner.x, right, y, '─', rule_style);
            continue;
        }

        if row.pinned {
            buf.set_string(inner.x, y, PIN_MARKER, Style::default().fg(Color::Cyan));
        }
        if !row.pct.is_empty() {
            right_str(buf, pct_x, y, COL_PCT, &row.pct, DIM);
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
        } else if !row.current.is_empty() {
            cur_x
        } else if !row.total.is_empty() {
            tot_x
        } else if !row.pct.is_empty() {
            pct_x
        } else {
            right.saturating_sub(spark_w).saturating_sub(spark_gap)
        };
        let max_label_w = right_col_x.saturating_sub(label_x.saturating_add(1)) as usize;

        let row_hl_needle = if in_software_section && row.key != Some("software") {
            filter_needle.as_str()
        } else {
            ""
        };
        let mut lbl_start = label_x;
        let mut used_prefix_w = 0usize;
        if row.has_children {
            buf.set_string(lbl_start, y, indicator, TREE_STYLE);
            lbl_start += indicator.width() as u16;
            used_prefix_w += indicator.width();
        }
        let rem_w = max_label_w.saturating_sub(used_prefix_w);
        if row.window_pid.is_some() && rem_w > 3 {
            let split_idx = row
                .label
                .find(" · ")
                .or_else(|| row.label.find(" ("))
                .unwrap_or(row.label.len());
            let name_raw = &row.label[..split_idx];
            let rest_raw = &row.label[split_idx..];
            let name_clipped = truncate_str(name_raw, rem_w);
            let name_w = name_clipped.width();
            draw_highlighted_str(
                buf,
                lbl_start,
                y,
                &name_clipped,
                row.label_style,
                row_hl_needle,
            );
            lbl_start += name_w as u16;
            if name_w + 2 <= rem_w {
                buf.set_string(lbl_start, y, " ❐", WINDOW_BADGE_STYLE);
                lbl_start += 2;
                let rest_rem = rem_w.saturating_sub(name_w + 2);
                if rest_rem > 0 && !rest_raw.is_empty() {
                    let rest_clipped = truncate_str(rest_raw, rest_rem);
                    draw_highlighted_str(
                        buf,
                        lbl_start,
                        y,
                        &rest_clipped,
                        row.label_style,
                        row_hl_needle,
                    );
                }
            }
        } else {
            let lbl_text = truncate_str(&row.label, rem_w);
            draw_highlighted_str(buf, lbl_start, y, &lbl_text, row.label_style, row_hl_needle);
        }

        if !row.freq.is_empty() {
            right_str(buf, frq_x, y, COL_FREQ, &row.freq, DIM);
        }
        if !row.temp.is_empty() {
            right_str(buf, tmp_x, y, COL_TEMP, &row.temp, DIM);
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
                    let (skip, vis_len, vis_max_raw) = hist.tail_stats(w);
                    let vis_max = vis_max_raw.max(1e-6);
                    let kind = chart_kind_of(key);
                    for ci in 0..vis_len {
                        let val = hist.tail_value(skip, ci);
                        let x = spark_x + (w - vis_len + ci) as u16;
                        let level = (val / vis_max * 7.0).round() as usize;
                        let ch = SPARK_CHARS[level.min(7)];
                        let color = match kind {
                            ChartKind::MemoryBytes => MEM_COLOR,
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
                    if cell.bg == Color::Reset {
                        cell.set_bg(CURSOR_BG);
                    }
                }
            }
        }
    }

    TreeViewport {
        data_y,
        scroll,
        vis_h,
        tree_x,
        sticky_top_row,
        sw_tab_hits,
    }
}

pub fn draw_charts(
    f: &mut Frame,
    area: Rect,
    keys: &[&'static str],
    pinned: &[&'static str],
    session: &SessionState,
    slot_height: u16,
    is_dragging: bool,
) {
    if keys.is_empty() || area.height == 0 {
        return;
    }

    let eff_slot_h = slot_height.max(4);
    let max_slots = (area.height / eff_slot_h).max(1) as usize;
    let shown_keys = &keys[..keys.len().min(max_slots)];

    for (i, &key) in shown_keys.iter().enumerate() {
        let y_offset = (i as u16).saturating_mul(eff_slot_h);
        if y_offset >= area.height {
            break;
        }
        let slot_h = eff_slot_h.min(area.height - y_offset);
        let chart_area = Rect::new(area.x, area.y + y_offset, area.width, slot_h);
        let axis_w = chart_area.width.min(7);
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
            .or_else(|| data.and_then(|b| b.back()))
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
            Some(b) => b.tail_stats(vis_w),
            None => (0, 0, 0.0),
        };
        let kind = chart_kind_of(key);
        let scale_max = match kind {
            ChartKind::MemoryBytes => nice_bytes_scale(vis_max),
            ChartKind::BytesRate => nice_rate_scale(vis_max),
            _ => nice_scale(vis_max),
        };

        let scale_h = axis_area.height;
        let fmt_axis = |v: f64| -> String {
            match kind {
                ChartKind::MemoryBytes => fmt_axis_bytes(v),
                ChartKind::BytesRate => fmt_axis_rate(v),
                ChartKind::WakeupsRate => fmt_axis_wakeups(v),
                ChartKind::Power => fmt_axis_power(v),
            }
        };
        let buf = f.buffer_mut();
        if axis_area.width > 1 && scale_h > 0 {
            let label_w = axis_area.width.saturating_sub(1);
            let mut put_axis = |row: u16, val: f64| {
                let s = fmt_axis(val);
                let clipped = truncate_str(&s, label_w as usize);
                right_str(buf, axis_area.x, axis_area.y + row, label_w, &clipped, DIM);
            };
            put_axis(0, scale_max);
            if scale_h >= 3 {
                put_axis(scale_h / 2, scale_max / 2.0);
            }
            if scale_h >= 2 {
                put_axis(scale_h - 1, 0.0);
            }
        }

        let is_sw_power = key == "software"
            || key.starts_with("pid.")
            || key.starts_with("grp.pwr.")
            || key.starts_with("pio.");
        let pfx = session
            .prefix_by_key
            .get(key)
            .copied()
            .unwrap_or(if is_sw_power {
                PowerPrefix::Estimated
            } else {
                PowerPrefix::Exact
            })
            .symbol();
        let title_value = match kind {
            ChartKind::MemoryBytes => human_bytes(current),
            ChartKind::BytesRate => human_rate(current).trim().to_string(),
            ChartKind::WakeupsRate => fmt_wakeups_rate(current).trim().to_string(),
            ChartKind::Power => {
                if is_sw_power {
                    format!("{pfx}{}", fmt_adaptive_power(current as f32).trim())
                } else if current.abs() < 0.1 && current.abs() > 0.0 {
                    format!("{pfx}{:.1} mW", current * 1000.0)
                } else {
                    format!("{pfx}{:.3} W", current)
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
        let border_st = if i == 0 && is_dragging {
            Style::default().fg(Color::Cyan)
        } else {
            DIM
        };
        let chart_inner =
            draw_bordered_box(buf, plot_area, border_st, &title, title_style, inspector);
        if i == 0 && plot_area.width > 14 {
            let grip = " ⇕ ";
            let gx = plot_area.right().saturating_sub(5);
            let gst = if is_dragging {
                BOLD.fg(Color::Cyan)
            } else {
                DIM
            };
            buf.set_string(gx, plot_area.y, grip, gst);
        }

        if chart_inner.width == 0 || chart_inner.height == 0 || scale_max <= 0.0 {
            continue;
        }

        let Some(hist) = data else {
            continue;
        };
        let inner_h = chart_inner.height as usize;
        let max_eighths = inner_h * 8;
        let bottom_y = chart_inner.y + chart_inner.height - 1;

        for ci in 0..vis_len {
            let val = hist.tail_value(skip, ci);
            let x = chart_inner.x + (vis_w.saturating_sub(vis_len) + ci) as u16;
            if x >= chart_inner.right() {
                continue;
            }
            let color = match kind {
                ChartKind::MemoryBytes => MEM_COLOR,
                ChartKind::BytesRate => Color::Rgb(80, 140, 255),
                ChartKind::WakeupsRate => WAKEUP_COLOR,
                ChartKind::Power => power_color(val as f32),
            };
            let raw_eighths = (val / scale_max * max_eighths as f64).round() as usize;
            let bar_eighths = if val > 0.0 && raw_eighths == 0 {
                1
            } else {
                raw_eighths.min(max_eighths)
            };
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
                    (
                        "   (↑↓ move · ←→ expand/collapse · Enter keep · Esc clear)",
                        DIM,
                    ),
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
                    ("w", key_style),
                    (" win  ", plain),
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

/// How the five software tabs are written in the section header, from the
/// widest form to the narrowest. Every form but the last shows all five tabs,
/// so that none is out of sight or out of reach of the mouse; which form is
/// used is decided before drawing, so a strip never ends in the middle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabStrip {
    /// ` Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ `
    Full,
    /// ` Pwr¹ | Mem² | Disk³ | Net⁴ | Wake⁵ `
    Compact,
    /// `Pwr¹|Mem²|Disk³|Net⁴|Wake⁵`
    Tight,
    /// The active tab by name, the others by their number: `¹|Mem²|³|⁴|⁵`.
    Numbers,
    /// The active tab alone: `Mem²`.
    ActiveOnly,
    /// No room for any tab.
    Nothing,
}

impl TabStrip {
    /// The text of each tab, in the order of [`SoftwareMode::ALL`]; `None`
    /// for a tab this form leaves out.
    fn texts(self, active: SoftwareMode) -> [Option<String>; 5] {
        SoftwareMode::ALL.map(|mode| {
            let compact = mode.compact_tab_label();
            match self {
                Self::Full => Some(format!(" {} ", mode.tab_label())),
                Self::Compact => Some(format!(" {compact} ")),
                Self::Tight => Some(compact.to_string()),
                Self::Numbers if mode == active => Some(compact.to_string()),
                // The number is the last character of every label.
                Self::Numbers => compact.chars().last().map(String::from),
                Self::ActiveOnly if mode == active => Some(compact.to_string()),
                Self::ActiveOnly | Self::Nothing => None,
            }
        })
    }

    /// Columns the strip takes with `active` selected, separators included.
    fn width(self, active: SoftwareMode) -> u16 {
        let texts = self.texts(active);
        let shown = texts.iter().flatten().count() as u16;
        let text_w: u16 = texts.iter().flatten().map(|t| t.width() as u16).sum();
        text_w + shown.saturating_sub(1)
    }

    /// The widest form that fits into `avail` columns.
    fn fitting(avail: u16, active: SoftwareMode) -> Self {
        [
            Self::Full,
            Self::Compact,
            Self::Tight,
            Self::Numbers,
            Self::ActiveOnly,
        ]
        .into_iter()
        .find(|form| form.width(active) <= avail)
        .unwrap_or(Self::Nothing)
    }
}

/// The smallest help overlay that is drawn: its frame and enough of its text
/// to be of use.
const HELP_MIN_SIZE: (u16, u16) = (36, 10);
/// The smallest terminal (columns, rows) the help overlay is drawn in: its
/// smallest size and a margin of one cell on every side.
pub const HELP_MIN_TERMINAL: (u16, u16) = (HELP_MIN_SIZE.0 + 2, HELP_MIN_SIZE.1 + 2);
/// The largest the overlay gets: lines of text longer than this are tiring
/// to read, and the tree should stay visible around it on a large terminal.
const HELP_MAX_SIZE: (u16, u16) = (124, 48);
/// Narrower than this (inside the frame), the two columns of the explain
/// page are drawn one under the other.
const HELP_TWO_COLUMNS_FROM: u16 = 72;

const HELP_BG: Color = Color::Rgb(22, 24, 30);

/// The two pages of the `?` overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HelpPage {
    /// The selected row and the documentation of its numbers.
    #[default]
    Explain,
    /// The keys and the symbols.
    Keys,
}

impl HelpPage {
    pub fn other(self) -> Self {
        match self {
            Self::Explain => Self::Keys,
            Self::Keys => Self::Explain,
        }
    }
}

/// What [`draw_help_overlay`] shows.
pub struct HelpView<'a> {
    pub page: HelpPage,
    pub explanation: &'a Explanation,
    /// Lines of the explain page scrolled off its top.
    pub scroll: u16,
}

/// The size of the help overlay in `area`, if `area` has room for one.
fn help_overlay_size(area: Rect) -> Option<(u16, u16)> {
    let w = HELP_MAX_SIZE.0.min(area.width.saturating_sub(2));
    let h = HELP_MAX_SIZE.1.min(area.height.saturating_sub(2));
    (w >= HELP_MIN_SIZE.0 && h >= HELP_MIN_SIZE.1).then_some((w, h))
}

/// Whether [`draw_help_overlay`] draws anything in `area`.
pub fn help_overlay_fits(area: Rect) -> bool {
    help_overlay_size(area).is_some()
}

/// Draws the `?` overlay and returns the largest `scroll` that still brings
/// a new line into view (0 when everything fits, and for the keys page).
pub fn draw_help_overlay(f: &mut Frame, area: Rect, view: &HelpView<'_>) -> u16 {
    let Some((w, max_h)) = help_overlay_size(area) else {
        return 0;
    };
    // No taller than its text: what it does not cover stays readable.
    // (Inside the frame the text has a margin of one column on either side.)
    let layout = ExplainLayout::of(view.explanation, w.saturating_sub(4));
    let wanted = match view.page {
        HelpPage::Explain => layout.longest(),
        HelpPage::Keys => KEYS_PAGE_ROWS,
    };
    let h = u16::try_from(wanted + 2)
        .unwrap_or(max_h)
        .clamp(HELP_MIN_SIZE.1, max_h);
    let ox = area.x + (area.width - w) / 2;
    let oy = area.y + (area.height - h) / 2;
    let popup = Rect::new(ox, oy, w, h);

    let buf = f.buffer_mut();
    for y in popup.y..popup.bottom() {
        for x in popup.x..popup.right() {
            if let Some(c) = buf.cell_mut(Position::new(x, y)) {
                c.set_char(' ').set_style(Style::default().bg(HELP_BG));
            }
        }
    }

    let (title, hint) = match view.page {
        HelpPage::Explain => (
            format!(" {} — what these numbers are ", view.explanation.title),
            "? Esc close · Tab keys · ↑↓ other row · PgUp PgDn scroll",
        ),
        HelpPage::Keys => (
            " macpow — Controls & Epistemic Legend ".to_string(),
            "? Esc close · Tab explain the selected row",
        ),
    };
    let inner = draw_bordered_box(
        buf,
        popup,
        Style::default().fg(Color::Cyan).bg(HELP_BG),
        &title,
        BOLD.fg(Color::Cyan).bg(HELP_BG),
        Some(hint),
    );
    match view.page {
        HelpPage::Explain => draw_explain_page(buf, inner, &layout, view.scroll),
        HelpPage::Keys => {
            draw_keys_page(buf, inner);
            0
        }
    }
}

/// One line of the explain page: pieces of text, each with its style.
type HelpLine = Vec<(String, Style)>;

/// `text` broken into lines of at most `width` columns, at spaces. A word
/// longer than a line is cut.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        while word.width() > width {
            // Cut what fits off the front of an overlong word.
            let mut head = String::new();
            for ch in word.chars() {
                if (head.width() + ch.to_string().width()) > width {
                    break;
                }
                head.push(ch);
            }
            if head.is_empty() {
                break;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            word = word[head.len()..].to_string();
            lines.push(head);
        }
        if line.is_empty() {
            line = word;
        } else if line.width() + 1 + word.width() <= width {
            line.push(' ');
            line.push_str(&word);
        } else {
            lines.push(std::mem::replace(&mut line, word));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The left column: the facts about the selected row.
fn fact_lines(facts: &[Fact], width: usize) -> Vec<HelpLine> {
    /// Where values begin, so that they line up under each other.
    const NAME_WIDTH: usize = 15;
    let heading = BOLD.fg(Color::White).bg(HELP_BG);
    let name_style = Style::default().fg(Color::Gray).bg(HELP_BG);
    let value_style = Style::default().fg(Color::White).bg(HELP_BG);
    let text_style = Style::default().fg(Color::Cyan).bg(HELP_BG);
    let mut lines = Vec::new();
    for fact in facts {
        match fact {
            Fact::Heading(text) => lines.push(vec![(truncate_str(text, width), heading)]),
            Fact::Pair(name, value) => {
                // A long name (a host) pushes its value to the right, and
                // gives way before the value does.
                let room_for_name = width.saturating_sub(value.width() + 2).max(NAME_WIDTH);
                let name = truncate_str(name, room_for_name.min(width));
                let pad = NAME_WIDTH.max(name.width() + 2) - name.width();
                let room = width.saturating_sub(name.width() + pad);
                lines.push(vec![
                    (format!("{name}{}", " ".repeat(pad)), name_style),
                    (truncate_str(value, room), value_style),
                ]);
            }
            Fact::Text(text) => lines.extend(
                wrap_text(text, width)
                    .into_iter()
                    .map(|l| vec![(l, text_style)]),
            ),
            Fact::Blank => lines.push(Vec::new()),
        }
    }
    lines
}

/// The right column: the documentation.
fn doc_lines(docs: &[Doc], width: usize) -> Vec<HelpLine> {
    let heading = BOLD.fg(Color::Yellow).bg(HELP_BG);
    let body = Style::default().fg(Color::Gray).bg(HELP_BG);
    let mut lines = Vec::new();
    for (i, doc) in docs.iter().enumerate() {
        if i > 0 {
            lines.push(Vec::new());
        }
        lines.push(vec![(truncate_str(&doc.heading, width), heading)]);
        lines.extend(
            wrap_text(&doc.body, width)
                .into_iter()
                .map(|l| vec![(l, body)]),
        );
    }
    lines
}

fn draw_help_lines(buf: &mut Buffer, area: Rect, lines: &[HelpLine], scroll: u16) {
    for (line, y) in lines
        .iter()
        .skip(scroll as usize)
        .zip(area.y..area.bottom())
    {
        let mut x = area.x;
        for (text, style) in line {
            if x >= area.right() {
                break;
            }
            let text = truncate_str(text, (area.right() - x) as usize);
            buf.set_string(x, y, &text, *style);
            x += text.width() as u16;
        }
    }
}

/// The explain page laid out for a text width: its lines, in one column or
/// in two.
enum ExplainLayout {
    Two {
        facts: Vec<HelpLine>,
        docs: Vec<HelpLine>,
        left_w: u16,
    },
    /// One under the other: the row first, then what its numbers mean.
    One(Vec<HelpLine>),
}

impl ExplainLayout {
    fn of(e: &Explanation, text_w: u16) -> Self {
        if text_w >= HELP_TWO_COLUMNS_FROM {
            let left_w = (text_w * 2 / 5).clamp(32, 46);
            // (Three columns between the two: a space, the rule, a space.)
            let right_w = text_w - left_w - 3;
            Self::Two {
                facts: fact_lines(&e.facts, left_w as usize),
                docs: doc_lines(&e.docs, right_w as usize),
                left_w,
            }
        } else {
            let mut lines = fact_lines(&e.facts, text_w as usize);
            lines.push(Vec::new());
            lines.extend(doc_lines(&e.docs, text_w as usize));
            Self::One(lines)
        }
    }

    /// The number of lines of its longer column.
    fn longest(&self) -> usize {
        match self {
            Self::Two { facts, docs, .. } => facts.len().max(docs.len()),
            Self::One(lines) => lines.len(),
        }
    }
}

/// The explain page in `inner`; returns the largest useful scroll.
fn draw_explain_page(buf: &mut Buffer, inner: Rect, layout: &ExplainLayout, scroll: u16) -> u16 {
    if inner.width < 4 || inner.height == 0 {
        return 0;
    }
    let text = Rect::new(inner.x + 1, inner.y, inner.width - 2, inner.height);
    let max_scroll = layout.longest().saturating_sub(text.height as usize) as u16;
    let scroll = scroll.min(max_scroll);
    match layout {
        ExplainLayout::Two {
            facts,
            docs,
            left_w,
        } => {
            let left = Rect::new(text.x, text.y, *left_w, text.height);
            let right_x = text.x + left_w + 3;
            let right = Rect::new(
                right_x,
                text.y,
                text.right().saturating_sub(right_x),
                text.height,
            );
            for y in text.y..text.bottom() {
                if let Some(c) = buf.cell_mut(Position::new(text.x + left_w + 1, y)) {
                    c.set_char('│').set_style(DIM.bg(HELP_BG));
                }
            }
            draw_help_lines(buf, left, facts, scroll);
            draw_help_lines(buf, right, docs, scroll);
        }
        ExplainLayout::One(lines) => draw_help_lines(buf, text, lines, scroll),
    }
    // Signs in the margin that there is more above or below.
    let mark = Style::default().fg(Color::Cyan).bg(HELP_BG);
    if scroll > 0 {
        buf.set_string(inner.right() - 1, inner.y, "▲", mark);
    }
    if scroll < max_scroll {
        buf.set_string(inner.right() - 1, inner.bottom() - 1, "▼", mark);
    }
    max_scroll
}

/// Rows of the keys page: its longer list.
const KEYS_PAGE_ROWS: usize = 19;

fn draw_keys_page(buf: &mut Buffer, inner: Rect) {
    let bg = Style::default().bg(HELP_BG);
    let kst = Style::default().fg(Color::Yellow).bg(HELP_BG);
    let hst = BOLD.bg(HELP_BG);
    let dst = Style::default().fg(Color::Gray).bg(HELP_BG);

    let left_rows: &[(&str, &str)] = &[
        ("Navigation & Tree", ""),
        ("↑/↓  j/k", "Move cursor (PgUp/PgDn/Home/End)"),
        ("←/→  h/l/Enter", "Fold/unfold or jump parent/child"),
        ("+ / -", "Expand all / Collapse all"),
        ("Space / u", "Pin chart / unpin newest"),
        ("?", "Explain the selected row"),
        ("", ""),
        ("Slices & Filters", ""),
        ("Tab / m / 1-5", "Tabs: Power·Mem·Disk·Net·Wake"),
        ("s", "Sort: total/used → rate/delta → name"),
        ("g", "Toggle causal process tree vs PIDs"),
        ("z", "Quiet mode (hide idle <10 mW rows)"),
        ("/", "Filter Software by name, tag, PID"),
        ("", ""),
        ("Session & Actions", ""),
        ("w", "Focus window of ❐ app/process"),
        ("p / r", "Pause live / Reset totals & timer"),
        ("y / x", "Copy report / Send SIGTERM"),
        ("a  /  i", "Cycle SMA (0/5/10s) / redraw rate"),
    ];

    let right_rows: &[(&str, &str)] = &[
        ("Provenance & Symbols", ""),
        ("0.123 W", "Direct hardware rail / counter"),
        ("≈0.123 W", "Physical / proportional model"),
        ("≤0.123 W", "USB descriptor upper bound"),
        ("n/a", "Gated rail without fallback"),
        ("❐", "Has desktop window (press w)"),
        ("[no-sleep]", "Holds macOS sleep/display lock"),
        ("[dead]", "Exited <30s ago (totals kept)"),
        ("", ""),
        ("System Signals", ""),
        ("% col", "Share of Totals (Wh / RAM / I/O)"),
        ("swap / Warn", "VM swap rate / memory pressure"),
        ("Thermal: *", "OS thermal throttling pressure"),
        ("MIE %", "Panel backlight energy throttle"),
        ("", ""),
        ("Layouts", ""),
        ("Latin", "Keys by the letter they type"),
        ("Other", "Keys by their ANSI position"),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn strip_text(form: TabStrip, active: SoftwareMode) -> String {
        form.texts(active)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("|")
    }

    #[test]
    fn every_form_of_the_tab_strip_is_as_wide_as_its_text() {
        let active = SoftwareMode::Memory;
        for (form, text) in [
            (
                TabStrip::Full,
                " Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ ",
            ),
            (TabStrip::Compact, " Pwr¹ | Mem² | Disk³ | Net⁴ | Wake⁵ "),
            (TabStrip::Tight, "Pwr¹|Mem²|Disk³|Net⁴|Wake⁵"),
            (TabStrip::Numbers, "¹|Mem²|³|⁴|⁵"),
            (TabStrip::ActiveOnly, "Mem²"),
            (TabStrip::Nothing, ""),
        ] {
            assert_eq!(strip_text(form, active), text, "{form:?}");
            assert_eq!(form.width(active), text.width() as u16, "{form:?}");
        }
    }

    #[test]
    fn the_widest_form_that_fits_is_chosen_and_never_a_part_of_one() {
        let active = SoftwareMode::Wakeups;
        let fitting = |avail| TabStrip::fitting(avail, active);
        assert_eq!(fitting(200), TabStrip::Full);
        assert_eq!(fitting(44), TabStrip::Full);
        assert_eq!(fitting(43), TabStrip::Compact);
        assert_eq!(fitting(36), TabStrip::Compact);
        assert_eq!(fitting(35), TabStrip::Tight);
        assert_eq!(fitting(26), TabStrip::Tight);
        assert_eq!(fitting(25), TabStrip::Numbers);
        assert_eq!(fitting(13), TabStrip::Numbers);
        assert_eq!(fitting(12), TabStrip::ActiveOnly);
        assert_eq!(fitting(5), TabStrip::ActiveOnly);
        assert_eq!(fitting(4), TabStrip::Nothing);
        assert_eq!(fitting(0), TabStrip::Nothing);
        // Whatever fits shows the active tab, and all five down to `Numbers`.
        for avail in 5..60 {
            let form = fitting(avail);
            let shown = form.texts(active).iter().flatten().count();
            assert!(form.width(active) <= avail, "{form:?} in {avail}");
            assert!(shown == 5 || form == TabStrip::ActiveOnly, "{form:?}");
            assert!(form.texts(active)[4].is_some(), "the active tab is shown");
        }
    }

    #[test]
    fn help_fits_exactly_from_its_minimum_terminal_size() {
        let (w, h) = HELP_MIN_TERMINAL;
        assert!(help_overlay_fits(Rect::new(0, 0, w, h)));
        assert!(!help_overlay_fits(Rect::new(0, 0, w - 1, h)));
        assert!(!help_overlay_fits(Rect::new(0, 0, w, h - 1)));
        assert!(help_overlay_fits(Rect::new(0, 0, 200, 60)));
        assert!(!help_overlay_fits(Rect::new(0, 0, 0, 0)));
    }
}
