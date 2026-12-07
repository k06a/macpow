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

/// Whether `value`, rounded to the `decimals` places it is about to be
/// printed with, is still below `limit`.
///
/// A unit is chosen by this, not by the value as it is: 999.996 mWh is below
/// 1000 and would be printed as "1000.00 mWh", in the smaller unit and one
/// character wider than its column, where "1.000 Wh" is meant.
fn prints_below(value: f64, decimals: i32, limit: f64) -> bool {
    let scale = 10f64.powi(decimals);
    (value.abs() * scale).round() / scale < limit
}

pub fn fmt_wh(wh: f64) -> String {
    let wh = wh + 0.0;
    let mwh = wh * 1000.0 + 0.0;
    if prints_below(mwh, 2, 1000.0) {
        format!("{:>8.2} mWh", mwh)
    } else {
        format!("{:>9.3} Wh", wh)
    }
}

pub fn fmt_wh_est(wh: f64) -> String {
    format!("≈{}", fmt_wh(wh).trim_start())
}

pub fn fmt_adaptive_power(watts: f32) -> String {
    let w = watts + 0.0;
    let mw = w * 1000.0;
    if prints_below(mw as f64, 1, 1000.0) {
        format!("{:>6.1} mW", mw)
    } else {
        format!("{:>7.3} W", w)
    }
}

pub fn fmt_adaptive_power_est(watts: f32) -> String {
    format!("≈{}", fmt_adaptive_power(watts).trim_start())
}

pub fn fmt_wakeups_rate(wps: f64) -> String {
    if prints_below(wps, 1, 1000.0) {
        format!("{:>7.1}/s", wps)
    } else {
        format!("{:>6.1}k/s", wps / 1000.0)
    }
}

pub fn fmt_count(n: u64) -> String {
    if n < 1_000 {
        format!("{n}")
    } else if prints_below(n as f64 / 1_000.0, 1, 1000.0) {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    }
}

/// An Ethernet link speed: "100 Mbps", "1 Gbps", "2.5 Gbps".
pub fn fmt_link_speed(mbps: u32) -> String {
    if mbps < 1000 {
        format!("{mbps} Mbps")
    } else if mbps.is_multiple_of(1000) {
        format!("{} Gbps", mbps / 1000)
    } else {
        format!("{:.1} Gbps", mbps as f64 / 1000.0)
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
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if prints_below(bps, 0, 1024.0) {
        format!("{:>7.0} B/s", bps)
    } else if prints_below(bps / KB, 1, 1024.0) {
        format!("{:>7.1} KB/s", bps / KB)
    } else {
        format!("{:>7.1} MB/s", bps / MB)
    }
}

pub fn human_bytes(b: f64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if prints_below(b, 0, 1024.0) {
        format!("{:.0} B", b)
    } else if prints_below(b / KB, 1, 1024.0) {
        format!("{:.1} KB", b / KB)
    } else if prints_below(b / MB, 1, 1024.0) {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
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

/// The shortcut a typed character stands for: the character of one of
/// macpow's keys, lower-cased.
///
/// * On a Latin layout (ABC, Dvorak, AZERTY, German …) a shortcut is the
///   character it is named after: `q` quits wherever the layout puts Q.
///   That is what users of such layouts expect of a terminal program, and
///   it means the shortcuts are *not* at their ANSI positions there.
/// * On a layout of another script (Cyrillic, Hebrew, Arabic, Greek, Thai …)
///   no key types `q`, so a shortcut is the key at its ANSI position, found
///   through the active layout (`process_utils::layout_key`). That holds for
///   the characters such a layout types in ASCII too: the Hebrew layout has
///   `/` on the Q key, and that key is still "quit".
/// * Latin letters are always themselves (Caps Lock types them on several
///   non-Latin layouts).
pub fn normalize_shortcut_char(c: char) -> char {
    if c.is_ascii_alphabetic() {
        return c.to_ascii_lowercase();
    }
    normalize_with_layout(c, crate::process_utils::layout_key(c))
}

/// [`normalize_shortcut_char`] for a character that is not a Latin letter,
/// given what the layout says about it (`None`: the layout cannot be asked,
/// as in tests off the main thread; a table of the Russian and Ukrainian
/// layouts stands in then).
fn normalize_with_layout(c: char, layout: Option<crate::process_utils::LayoutKey>) -> char {
    use crate::process_utils::LayoutKey;
    match layout {
        // On a layout of another script, whatever a key types (in that
        // script or in ASCII) stands for the key.
        Some(LayoutKey {
            ascii: Some(key),
            latin_layout: false,
        }) => return key,
        // On a Latin layout only a character outside ASCII does, as it
        // cannot be a shortcut by itself (`ı` on the I key of "Turkish Q –
        // PC", `ß` on the minus key of German).
        // The digit keys are left out: AZERTY types `& é " ' (` with them,
        // and mapping `é` to tab 2 while `&` stays `&` would work for one
        // tab in five.
        Some(LayoutKey {
            ascii: Some(key),
            latin_layout: true,
        }) if !c.is_ascii() && !key.is_ascii_digit() => return key,
        _ => {}
    }
    if c.is_ascii() {
        return c.to_ascii_lowercase();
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
        'г' | 'Г' => 'u',
        'і' | 'І' => 's',
        'ї' | 'Ї' => ']',
        'є' | 'Є' => '\'',
        other => other.to_ascii_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_utils::LayoutKey;

    #[test]
    fn a_value_that_rounds_up_to_the_next_unit_is_printed_in_it() {
        // Each was printed in the smaller unit with one digit too many:
        // "1000.00 mWh", "1000.0 mW", "1000.0/s", "1000.0k", "1024 B/s" …
        assert_eq!(fmt_wh(0.999_996).trim(), "1.000 Wh");
        assert_eq!(fmt_wh(0.999_994).trim(), "999.99 mWh");
        assert_eq!(fmt_wh(-0.999_996).trim(), "-1.000 Wh");
        assert_eq!(fmt_adaptive_power(0.999_96).trim(), "1.000 W");
        assert_eq!(fmt_adaptive_power(0.999_94).trim(), "999.9 mW");
        assert_eq!(fmt_wakeups_rate(999.96).trim(), "1.0k/s");
        assert_eq!(fmt_wakeups_rate(999.94).trim(), "999.9/s");
        assert_eq!(fmt_count(999_960), "1.00M");
        assert_eq!(fmt_count(999_940), "999.9k");
        assert_eq!(human_rate(1023.6).trim(), "1.0 KB/s");
        assert_eq!(human_rate(1023.4).trim(), "1023 B/s");
        assert_eq!(human_rate(1024.0 * 1023.96).trim(), "1.0 MB/s");
        assert_eq!(human_bytes(1023.6), "1.0 KB");
        assert_eq!(human_bytes(1024.0 * 1023.96), "1.0 MB");
        assert_eq!(human_bytes(1024.0 * 1024.0 * 1023.96), "1.00 GB");
    }

    #[test]
    fn values_away_from_a_unit_boundary_print_as_before() {
        assert_eq!(fmt_wh(0.0).trim(), "0.00 mWh");
        assert_eq!(fmt_wh(0.0123).trim(), "12.30 mWh");
        assert_eq!(fmt_wh(12.3456).trim(), "12.346 Wh");
        assert_eq!(fmt_adaptive_power(0.0).trim(), "0.0 mW");
        assert_eq!(fmt_adaptive_power(0.25).trim(), "250.0 mW");
        assert_eq!(fmt_adaptive_power(2.5).trim(), "2.500 W");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1_000), "1.0k");
        assert_eq!(fmt_count(2_500_000), "2.50M");
        assert_eq!(human_rate(0.0).trim(), "0 B/s");
        assert_eq!(human_bytes(1536.0), "1.5 KB");
        // The columns keep their width across the boundary.
        for wh in [0.5, 0.999_994, 0.999_996, 1.5] {
            assert_eq!(fmt_wh(wh).chars().count(), 12, "{:?}", fmt_wh(wh));
        }
    }

    #[test]
    fn link_speeds_keep_their_fraction() {
        assert_eq!(fmt_link_speed(100), "100 Mbps");
        assert_eq!(fmt_link_speed(1000), "1 Gbps");
        assert_eq!(fmt_link_speed(2500), "2.5 Gbps"); // was "2 Gbps"
        assert_eq!(fmt_link_speed(5000), "5 Gbps");
        assert_eq!(fmt_link_speed(10_000), "10 Gbps");
    }

    // What the layouts type is taken from the layouts installed with macOS
    // 27 (`UCKeyTranslate` over their key tables).
    const NOT_BOUND: Option<LayoutKey> = Some(LayoutKey {
        ascii: None,
        latin_layout: true,
    });
    fn on_latin(key: char) -> Option<LayoutKey> {
        Some(LayoutKey {
            ascii: Some(key),
            latin_layout: true,
        })
    }
    fn on_other_script(key: Option<char>) -> Option<LayoutKey> {
        Some(LayoutKey {
            ascii: key,
            latin_layout: false,
        })
    }

    #[test]
    fn latin_letters_are_always_themselves() {
        for c in ['q', 'Q', 'j', 'X'] {
            assert_eq!(normalize_shortcut_char(c), c.to_ascii_lowercase());
        }
    }

    #[test]
    fn on_a_layout_of_another_script_a_shortcut_is_the_key_at_its_position() {
        // Russian: Й is on the Q key.
        assert_eq!(normalize_with_layout('й', on_other_script(Some('q'))), 'q');
        // Hebrew types `/` with the Q key and `.` with the slash key.
        assert_eq!(normalize_with_layout('/', on_other_script(Some('q'))), 'q');
        assert_eq!(normalize_with_layout('.', on_other_script(Some('/'))), '/');
        // Greek types `;` with the Q key.
        assert_eq!(normalize_with_layout(';', on_other_script(Some('q'))), 'q');
        // The digit row types the digits on all three: tabs 1 to 5.
        assert_eq!(normalize_with_layout('3', on_other_script(Some('3'))), '3');
        // A character none of macpow's keys types stays what it is: `?` on
        // the Russian layout is Shift+7.
        assert_eq!(normalize_with_layout('?', on_other_script(None)), '?');
        assert_eq!(normalize_with_layout('№', on_other_script(None)), '№');
    }

    #[test]
    fn on_a_latin_layout_a_shortcut_is_the_character_typed() {
        // Dvorak types `'` with the Q key and `z` with the slash key: the
        // quote is not "quit", and `/` (typed elsewhere) is still "filter".
        assert_eq!(normalize_with_layout('\'', on_latin('q')), '\'');
        assert_eq!(normalize_with_layout('/', NOT_BOUND), '/');
        // AZERTY types `& é " ' (` with the digit keys. None of them is a
        // tab; the digits themselves (with Shift) are.
        assert_eq!(normalize_with_layout('&', on_latin('1')), '&');
        assert_eq!(normalize_with_layout('é', on_latin('2')), 'é');
        assert_eq!(normalize_with_layout('2', NOT_BOUND), '2');
        // A character outside ASCII has no meaning of its own and stands for
        // its key: "Turkish Q – PC" types `ı` with the I key, German `ß`
        // with the minus key.
        assert_eq!(normalize_with_layout('ı', on_latin('i')), 'i');
        assert_eq!(normalize_with_layout('ß', on_latin('-')), '-');
    }

    #[test]
    fn without_a_layout_to_ask_the_russian_and_ukrainian_table_stands_in() {
        for (typed, key) in [('й', 'q'), ('Й', 'q'), ('ч', 'x'), ('н', 'y'), ('г', 'u')] {
            assert_eq!(normalize_with_layout(typed, None), key);
        }
        assert_eq!(normalize_with_layout('/', None), '/');
        assert_eq!(normalize_with_layout('?', None), '?');
        assert_eq!(normalize_with_layout('5', None), '5');
    }
}
