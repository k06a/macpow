use ratatui::style::{Color, Modifier, Style};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
pub const DIM: Style = Style::new().fg(Color::DarkGray);
pub const DATA_STYLE: Style = Style::new().fg(Color::Rgb(80, 140, 255));
pub const WAKEUP_COLOR: Color = Color::Rgb(215, 155, 255);
pub const WAKEUP_STYLE: Style = Style::new().fg(WAKEUP_COLOR);
pub const MEM_COLOR: Color = Color::Rgb(72, 209, 176);
pub const MEM_STYLE: Style = Style::new().fg(MEM_COLOR);
pub const SELF_PROC_COLOR: Color = Color::Rgb(255, 255, 255);
pub const LOW_POWER_GREEN: Color = Color::Rgb(46, 139, 87);
pub const PENDING: Style = Style::new().fg(Color::Magenta);
pub const TREE_STYLE: Style = Style::new().fg(Color::Reset);
pub const CURSOR_BG: Color = Color::Rgb(50, 50, 60);
pub const PIN_MARKER: &str = "▸ ";

pub const HISTORY_LEN: usize = 240;
pub const CHART_HEIGHT: u16 = 7;
pub const MIN_TREE_HEIGHT: u16 = 8;

pub const COL_PCT: u16 = 4;
pub const COL_FREQ: u16 = 10;
pub const COL_TEMP: u16 = 10;
pub const COL_CUR: u16 = 13;
pub const COL_TOT: u16 = 13;

pub const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '▇'];
pub const BAR_EIGHTHS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PowerPrefix {
    #[default]
    Exact,
    Estimated,
    MaxBound,
}

impl PowerPrefix {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Exact => "",
            Self::Estimated => "≈",
            Self::MaxBound => "≤",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartKind {
    Power,
    MemoryBytes,
    BytesRate,
    WakeupsRate,
}

pub fn chart_kind_of(key: &str) -> ChartKind {
    if key == "software_wk" || key.starts_with("pio.wk.") || key.starts_with("grp.wk.") {
        ChartKind::WakeupsRate
    } else if key == "software_mem" || key.starts_with("pio.mem.") || key.starts_with("grp.mem.") {
        ChartKind::MemoryBytes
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
        || key.starts_with("pio.dr.")
        || key.starts_with("pio.dw.")
        || key.starts_with("pio.rx.")
        || key.starts_with("pio.tx.")
        || key.starts_with("pio.disk.")
        || key.starts_with("pio.net.")
        || key.starts_with("grp.disk.")
        || key.starts_with("grp.net.")
        || key.starts_with("nep.")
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
    let wh = wh + 0.0;
    let mwh = wh * 1000.0 + 0.0;
    if mwh.abs() >= 1000.0 {
        format!("{:>9.3} Wh", wh)
    } else {
        format!("{:>8.2} mWh", mwh)
    }
}

pub fn fmt_wh_est(wh: f64) -> String {
    format!("≈{}", fmt_wh(wh).trim_start())
}

pub fn fmt_adaptive_power(watts: f32) -> String {
    let w = watts + 0.0;
    if w.abs() >= 1.0 {
        format!("{:>7.3} W", w)
    } else {
        format!("{:>6.1} mW", w * 1000.0)
    }
}

pub fn fmt_adaptive_power_est(watts: f32) -> String {
    format!("≈{}", fmt_adaptive_power(watts).trim_start())
}

pub fn fmt_wakeups_rate(wps: f64) -> String {
    if wps >= 1000.0 {
        format!("{:>6.1}k/s", wps / 1000.0)
    } else {
        format!("{:>7.1}/s", wps)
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

pub fn nice_rate_scale(max_bps: f64) -> f64 {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if max_bps <= 0.0 {
        return 64.0 * KB;
    }
    let steps = [
        KB,
        2.0 * KB,
        4.0 * KB,
        8.0 * KB,
        16.0 * KB,
        32.0 * KB,
        64.0 * KB,
        128.0 * KB,
        256.0 * KB,
        512.0 * KB,
        MB,
        2.0 * MB,
        4.0 * MB,
        8.0 * MB,
        16.0 * MB,
        32.0 * MB,
        64.0 * MB,
        128.0 * MB,
        256.0 * MB,
        512.0 * MB,
        GB,
        2.0 * GB,
        4.0 * GB,
        8.0 * GB,
        16.0 * GB,
        32.0 * GB,
    ];
    steps
        .iter()
        .copied()
        .find(|&s| s >= max_bps)
        .unwrap_or(max_bps * 1.1)
}

pub fn fmt_axis_rate(bps: f64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bps >= 10.0 * GB {
        format!("{:.0}G/s", bps / GB)
    } else if bps >= GB {
        format!("{:.1}G/s", bps / GB)
    } else if bps >= 10.0 * MB {
        format!("{:.0}M/s", bps / MB)
    } else if bps >= MB {
        format!("{:.1}M/s", bps / MB)
    } else if bps >= 10.0 * KB {
        format!("{:.0}K/s", bps / KB)
    } else if bps >= KB {
        format!("{:.1}K/s", bps / KB)
    } else if bps >= 1.0 {
        format!("{:.0}B/s", bps)
    } else {
        "0B/s".to_string()
    }
}

pub fn nice_bytes_scale(max_bytes: f64) -> f64 {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if max_bytes <= 0.0 {
        return 64.0 * MB;
    }
    let steps = [
        MB,
        2.0 * MB,
        4.0 * MB,
        8.0 * MB,
        16.0 * MB,
        32.0 * MB,
        64.0 * MB,
        128.0 * MB,
        256.0 * MB,
        512.0 * MB,
        GB,
        2.0 * GB,
        4.0 * GB,
        8.0 * GB,
        16.0 * GB,
        32.0 * GB,
        64.0 * GB,
        128.0 * GB,
        256.0 * GB,
        512.0 * GB,
        1024.0 * GB,
    ];
    steps
        .iter()
        .copied()
        .find(|&s| s >= max_bytes)
        .unwrap_or(max_bytes * 1.1)
}

pub fn fmt_axis_bytes(b: f64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if b >= 10.0 * GB {
        format!("{:.0}GB", b / GB)
    } else if b >= GB {
        format!("{:.1}GB", b / GB)
    } else if b >= 10.0 * MB {
        format!("{:.0}MB", b / MB)
    } else if b >= MB {
        format!("{:.1}MB", b / MB)
    } else if b >= KB {
        format!("{:.0}KB", b / KB)
    } else {
        "0B".to_string()
    }
}

pub fn fmt_signed_rate(bps: f64) -> String {
    if bps.abs() < 512.0 {
        "0 B/s".to_string()
    } else if bps > 0.0 {
        format!("+{}", human_rate(bps).trim_start())
    } else {
        format!("-{}", human_rate(-bps).trim_start())
    }
}

pub fn fmt_pct(pct: f32) -> String {
    if !pct.is_finite() || pct <= 0.0 {
        String::new()
    } else {
        let rounded = (pct.round() as u32).min(100);
        format!("{:>3}%", rounded)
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
/// active keyboard layout (live macOS `TISCopyCurrentKeyboardLayoutInputSource`
/// for ANY non-Latin script — Hebrew, Arabic, Ukrainian, Greek, Georgian, etc. —
/// with a static Cyrillic fallback for headless tests).
pub fn normalize_shortcut_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    if let Some(mapped) = crate::process_utils::tis_lookup_physical_ascii(c) {
        return mapped;
    }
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
        'ц' | 'Ц' => 'w',
        'і' | 'І' => 's',
        'ї' | 'Ї' => ']',
        'є' | 'Є' => '\'',
        other => other.to_ascii_lowercase(),
    }
}
