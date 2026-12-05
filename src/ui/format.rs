use ratatui::style::{Color, Modifier, Style};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
pub const DIM: Style = Style::new().fg(Color::DarkGray);
pub const DATA_STYLE: Style = Style::new().fg(Color::Rgb(80, 140, 255));
pub const WAKEUP_COLOR: Color = Color::Rgb(215, 155, 255);
pub const WAKEUP_STYLE: Style = Style::new().fg(WAKEUP_COLOR);
pub const SELF_PROC_COLOR: Color = Color::Rgb(100, 180, 255);
pub const LOW_POWER_GREEN: Color = Color::Rgb(46, 139, 87);
pub const PENDING: Style = Style::new().fg(Color::Magenta);
pub const TREE_STYLE: Style = Style::new().fg(Color::Reset);
pub const CURSOR_BG: Color = Color::Rgb(50, 50, 60);
pub const PIN_MARKER: &str = "▸ ";

pub const HISTORY_LEN: usize = 240;
pub const CHART_HEIGHT: u16 = 7;
pub const MIN_TREE_HEIGHT: u16 = 8;

pub const COL_FREQ: u16 = 10;
pub const COL_TEMP: u16 = 14;
pub const COL_MEM: u16 = 11;
pub const COL_CUR: u16 = 13;
pub const COL_TOT: u16 = 13;

pub const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '▇'];
pub const BAR_EIGHTHS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartKind {
    Power,
    BytesRate,
    WakeupsRate,
}

pub fn chart_kind_of(key: &str) -> ChartKind {
    if key == "software_wk" || key.starts_with("pio.wk.") || key.starts_with("grp.wk.") {
        ChartKind::WakeupsRate
    } else if matches!(
        key,
        "eth_down"
            | "eth_up"
            | "wifi_down"
            | "wifi_up"
            | "disk_read"
            | "disk_write"
            | "software_disk"
            | "software_net"
    ) || key.starts_with("usb_r.")
        || key.starts_with("usb_w.")
        || key.starts_with("pio.")
        || key.starts_with("grp.disk.")
        || key.starts_with("grp.net.")
    {
        ChartKind::BytesRate
    } else {
        ChartKind::Power
    }
}

pub fn power_color(w: f32) -> Color {
    match w {
        w if w < 1.0 => LOW_POWER_GREEN,
        w if w < 5.0 => Color::Rgb(220, 180, 0),
        w if w < 10.0 => Color::Rgb(255, 140, 0),
        _ => Color::Rgb(255, 50, 50),
    }
}

/// Strip the parenthesised variant suffix from a CoreDisplay preset name.
pub fn short_preset_name(full: &str) -> &str {
    full.split_once('(')
        .map(|(head, _)| head.trim_end())
        .unwrap_or(full)
        .trim()
}

/// Maps helper process names (`"Cursor Helper (Renderer)"`, `"Google Chrome Helper"`)
/// back to their parent application/family name so process grouping mirrors how
/// users mentally categorize running programs.
pub fn app_group_name(proc_name: &str) -> &str {
    let trimmed = proc_name.trim();
    let base = if let Some((head, _)) = trimmed.split_once(" Helper") {
        head.trim()
    } else {
        trimmed
    };
    for suffix in [
        " (Renderer)",
        " (GPU)",
        " (Plugin)",
        " (Alerts)",
        " (Networking)",
    ] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            let s = stripped.trim();
            if !s.is_empty() {
                return s;
            }
        }
    }
    if base.is_empty() {
        trimmed
    } else {
        base
    }
}

pub fn fmt_wh(wh: f64) -> String {
    let mwh = wh * 1000.0;
    if mwh.abs() >= 1000.0 {
        format!("{:>10.3} Wh", wh)
    } else {
        format!("{:>10.2} mWh", mwh)
    }
}

pub fn fmt_adaptive_power(watts: f32) -> String {
    let w = watts + 0.0;
    if w.abs() >= 1.0 {
        format!("{:>7.3} W", w)
    } else {
        format!("{:>6.1} mW", w * 1000.0)
    }
}

pub fn fmt_wakeups_rate(wps: f64) -> String {
    if wps >= 1000.0 {
        format!("{:>6.1}k/s", wps / 1000.0)
    } else {
        format!("{:>6.1} /s", wps)
    }
}

pub fn fmt_count(n: u64) -> String {
    if n < 1_000 {
        format!("{n}")
    } else if n < 1_000_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    }
}

pub fn fmt_elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn human_rate(bps: f64) -> String {
    match bps {
        b if b < 1024.0 => format!("{:>7.0} B/s", b),
        b if b < 1024.0 * 1024.0 => format!("{:>7.1} KB/s", b / 1024.0),
        b => format!("{:>7.1} MB/s", b / (1024.0 * 1024.0)),
    }
}

pub fn human_bytes(b: f64) -> String {
    match b {
        b if b < 1024.0 => format!("{:.0} B", b),
        b if b < 1024.0 * 1024.0 => format!("{:.1} KB", b / 1024.0),
        b if b < 1024.0 * 1024.0 * 1024.0 => format!("{:.1} MB", b / (1024.0 * 1024.0)),
        b => format!("{:.2} GB", b / (1024.0 * 1024.0 * 1024.0)),
    }
}

pub fn fmt_freq(mhz: f32) -> String {
    if mhz > 0.0 {
        format!("{:.0} MHz", mhz)
    } else {
        String::new()
    }
}

pub fn strip_control_chars(s: &str) -> String {
    if !s.chars().any(char::is_control) {
        return s.to_string();
    }
    s.chars().filter(|c| !c.is_control()).collect()
}

pub fn truncate_str(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if s.width() <= max_w {
        return s.to_string();
    }
    let mut w = 0;
    let mut end = 0;
    for (i, ch) in s.char_indices() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw > max_w.saturating_sub(1) {
            break;
        }
        w += cw;
        end = i + ch.len_utf8();
    }
    format!("{}…", &s[..end])
}

pub fn nice_scale(max_val: f64) -> f64 {
    if max_val <= 0.0 {
        return 1.0;
    }
    let steps = [
        0.0001, 0.0002, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0,
        5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0,
    ];
    steps
        .iter()
        .copied()
        .find(|&s| s >= max_val)
        .unwrap_or(max_val.ceil().max(1.0))
}

pub fn fmt_axis_power(w: f64) -> String {
    let mw = w * 1000.0;
    if w.abs() >= 1.0 {
        format!("{:.1}W", w)
    } else if mw.abs() >= 100.0 {
        format!("{:.0}mW", mw)
    } else if mw.abs() >= 1.0 {
        format!("{:.1}mW", mw)
    } else if mw.abs() > 0.0 {
        format!("{:.2}mW", mw)
    } else {
        "0mW".to_string()
    }
}

pub fn fmt_axis_wakeups(wps: f64) -> String {
    if wps >= 1000.0 {
        format!("{:.1}k/s", wps / 1000.0)
    } else if wps >= 10.0 {
        format!("{:.0}/s", wps)
    } else if wps > 0.0 {
        format!("{:.1}/s", wps)
    } else {
        "0/s".to_string()
    }
}

pub fn usage_bar(pct: f32) -> &'static str {
    const BARS: [&str; 11] = [
        "░░░░░░░░░░",
        "▓░░░░░░░░░",
        "▓▓░░░░░░░░",
        "▓▓▓░░░░░░░",
        "▓▓▓▓░░░░░░",
        "▓▓▓▓▓░░░░░",
        "▓▓▓▓▓▓░░░░",
        "▓▓▓▓▓▓▓░░░",
        "▓▓▓▓▓▓▓▓░░",
        "▓▓▓▓▓▓▓▓▓░",
        "▓▓▓▓▓▓▓▓▓▓",
    ];
    let filled = ((pct / 100.0) * 10.0).round().clamp(0.0, 10.0) as usize;
    BARS[filled]
}

/// Normalizes keyboard characters so shortcuts work regardless of Caps Lock or
/// active keyboard layout (standard Russian JCUKEN physical positions).
pub fn normalize_shortcut_char(c: char) -> char {
    match c {
        'й' | 'Й' => 'q',
        'к' | 'К' => 'r',
        'ь' | 'Ь' => 'm',
        'ы' | 'Ы' => 's',
        'ф' | 'Ф' => 'a',
        'ш' | 'Ш' => 'i',
        'р' | 'Р' => 'h',
        'о' | 'О' => 'j',
        'л' | 'Л' => 'k',
        'д' | 'Д' => 'l',
        'п' | 'П' => 'g',
        'я' | 'Я' => 'z',
        'з' | 'З' => 'p',
        'н' | 'Н' => 'y',
        'ч' | 'Ч' => 'x',
        other => other.to_ascii_lowercase(),
    }
}
