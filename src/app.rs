#![forbid(unsafe_code)]

use crate::metrics::SamplerOptions;
use crate::types::*;
use crate::ui::explain::{explain, ExplainInput};
use crate::ui::format::*;
use crate::ui::render::{
    draw_charts, draw_footer, draw_help_overlay, draw_tree_buf, help_overlay_fits, FooterPrompt,
    HeaderBadges, HelpView, TreeRenderView, HELP_MIN_TERMINAL,
};
use crate::ui::state::{
    accounted_usb_watts, active_process_slice_source, MetricsSma, ProcessSlice, SessionState,
    SoftwareMode,
};
use crate::ui::tree::{build_visible_rows, drop_rows_under, TreeRow, ViewConfig};
use ratatui::crossterm;
use ratatui::layout::Rect;
use ratatui::Frame;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

const DOUBLE_CLICK_MAX: Duration = Duration::from_millis(450);
const TOAST_DURATION: Duration = Duration::from_millis(2500);

#[derive(Clone, PartialEq, Eq)]
struct RowsCacheSig {
    gen_seq: u64,
    sma_window: u32,
    sw_mode: SoftwareMode,
    proc_slice: ProcessSlice,
    grouped: bool,
    quiet: bool,
    filter_query: String,
    keep_pid: Option<i32>,
    keep_root_pid: Option<i32>,
    collapsed_len: usize,
    collapsed_xor: usize,
    collapsed_sum: usize,
    pinned: Vec<&'static str>,
    machine_name: String,
}

/// The process a pending `x` confirmation is about. The pid alone would not
/// do: while the prompt is up the process can exit and its pid be given to
/// another one, so the start time is kept and checked again when the signal
/// is sent.
struct KillTarget {
    pid: i32,
    start_abstime: u64,
    name: String,
}

pub struct App {
    pub metrics: Metrics,
    pending_metrics: Option<Metrics>,
    pub cursor: usize,
    last_synced_cursor: usize,
    cursor_key: Option<&'static str>,
    /// The process the cursor's row belongs to: its own, or that of the
    /// process row above it.
    cursor_pid: Option<i32>,
    /// The pid of the cursor's row itself, if it is the row of one process.
    /// Such a row is found again by its pid, not by its key: the keys of
    /// process rows are recycled, and the key of a process that has exited
    /// is soon the key of another.
    cursor_row_pid: Option<i32>,
    cursor_root_pid: Option<i32>,
    pub session: SessionState,
    sma: MetricsSma,
    pub sma_window: u32,
    pub sw_mode: SoftwareMode,
    pub proc_slice: ProcessSlice,
    pub grouped: bool,
    pub quiet: bool,
    pub paused: bool,
    pub show_help: bool,
    /// Lines of the help overlay scrolled off its top, and how far that can
    /// go (known after a frame has been drawn).
    help_scroll: u16,
    help_max_scroll: u16,
    pub filter_editing: bool,
    pub filter_query: String,
    confirm_kill: Option<KillTarget>,
    toast: Option<(String, Instant)>,
    pub interval_ms: u64,
    sampling_interval_ms: u64,
    pub pinned: Vec<&'static str>,
    pub collapsed: HashSet<&'static str>,
    pub total_rows: usize,
    cached_rows: Vec<TreeRow>,
    rows_cache_sig: Option<RowsCacheSig>,
    has_forced_kept_row: bool,
    row_keys_cache: Vec<Option<&'static str>>,
    row_chart_keys_cache: Vec<Option<&'static str>>,
    row_parents_cache: Vec<Option<&'static str>>,
    row_pids_cache: Vec<Option<i32>>,
    row_window_pids_cache: Vec<Option<i32>>,
    row_root_pids_cache: Vec<Option<i32>>,
    row_labels_cache: Vec<String>,
    row_has_children: Vec<bool>,
    row_prefix_w: Vec<u16>,
    pub row_is_sep: Vec<bool>,
    pub machine_name: String,
    tree_x: u16,
    tree_data_y: u16,
    tree_scroll: usize,
    tree_vis_h: usize,
    preserve_scroll: bool,
    pub sticky_top_row: Option<usize>,
    pub chart_slot_height: u16,
    chart_top_y: Option<u16>,
    active_chart_slots: usize,
    /// The terminal area of the last frame drawn.
    last_area: Rect,
    dragging_chart_border: bool,
    sw_tab_hits: Vec<(u16, u16, u16, SoftwareMode)>,
    last_click: Option<(usize, Instant)>,
    dirty: bool,
}

impl App {
    pub const SAMPLER_OPTIONS: SamplerOptions = SamplerOptions {
        uncategorized_temps: false,
        wifi_ssid: false,
        full_power_assertions: false,
        // The Net tab shows each process's traffic by remote host.
        process_net_endpoints: true,
        // `--no-dns` turns this off.
        dns_lookups: true,
        temperatures: true,
        process_net_counters: true,
        process_windows: true,
        peripherals: true,
    };

    pub fn new(interval_ms: u64) -> Self {
        let machine_name = read_machine_name();
        Self {
            metrics: Metrics::default(),
            pending_metrics: None,
            cursor: 1,
            last_synced_cursor: 1,
            cursor_key: Some("system"),
            cursor_pid: None,
            cursor_row_pid: None,
            cursor_root_pid: None,
            session: SessionState::new(),
            sma: MetricsSma::new(0.0),
            sma_window: 0,
            sw_mode: SoftwareMode::default(),
            proc_slice: ProcessSlice::default(),
            grouped: true,
            quiet: false,
            paused: false,
            show_help: false,
            help_scroll: 0,
            help_max_scroll: 0,
            filter_editing: false,
            filter_query: String::new(),
            confirm_kill: None,
            toast: None,
            interval_ms,
            sampling_interval_ms: interval_ms,
            pinned: Vec::new(),
            collapsed: [
                "adapter",
                "vrm",
                "display",
                "ssd",
                "peripherals",
                "human_io",
                "ecpu",
                "pcpu",
                "gpu",
                "ane",
                "fabric",
                "wifi",
                "bluetooth",
                "usb",
                "fans",
                "usb0",
                "usb1",
                "usb2",
                "usb3",
                "usb4",
                "usb5",
                "usb6",
                "usb7",
                "ethernet",
                "trackpad",
            ]
            .into_iter()
            .collect(),
            total_rows: 0,
            cached_rows: Vec::new(),
            rows_cache_sig: None,
            has_forced_kept_row: false,
            row_keys_cache: Vec::new(),
            row_chart_keys_cache: Vec::new(),
            row_parents_cache: Vec::new(),
            row_pids_cache: Vec::new(),
            row_window_pids_cache: Vec::new(),
            row_root_pids_cache: Vec::new(),
            row_labels_cache: Vec::new(),
            row_has_children: Vec::new(),
            row_prefix_w: Vec::new(),
            row_is_sep: Vec::new(),
            machine_name,
            tree_x: 2,
            tree_data_y: 0,
            tree_scroll: 0,
            tree_vis_h: 0,
            preserve_scroll: true,
            sticky_top_row: None,
            chart_slot_height: CHART_HEIGHT,
            chart_top_y: None,
            active_chart_slots: 1,
            // Until the first frame is drawn: an ordinary terminal.
            last_area: Rect::new(0, 0, 120, 40),
            dragging_chart_border: false,
            sw_tab_hits: Vec::new(),
            last_click: None,
            dirty: true,
        }
    }

    pub fn mark_dirty(&mut self) {
        if !self.paused || self.toast.is_some() {
            self.dirty = true;
        }
    }

    /// The terminal has a new size: draw a frame for it, paused or not.
    /// A paused screen is only frozen in what it shows; left undrawn after a
    /// resize it is the old frame, cut off or rewrapped by the terminal.
    pub fn on_resize(&mut self) {
        self.dirty = true;
    }

    pub fn peek_dirty(&mut self) -> bool {
        if let Some((_, since)) = &self.toast {
            if since.elapsed() >= TOAST_DURATION {
                self.toast = None;
                self.dirty = true;
            }
        }
        self.dirty
    }

    pub fn take_dirty(&mut self) -> bool {
        let _ = self.peek_dirty();
        std::mem::replace(&mut self.dirty, false)
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
        self.dirty = true;
    }

    pub fn ingest(&mut self, m: Metrics) {
        if self.paused {
            self.pending_metrics = Some(m);
            return;
        }
        // Every sample has its tree built once, before the next one replaces
        // it. Some series are fed by the builder (the totals of a sub-folder
        // exist only once its rows are grouped), and with a redraw every 2
        // to 8 samples (`i`) they would otherwise get one value where every
        // other series gets one per sample. Normally the redraw or a key
        // press has built the tree already and this does nothing; doing it
        // here, rather than right after taking a sample, keeps a key press
        // that arrives together with a sample from paying for two builds.
        self.sync_rows_cache(false);
        self.session
            .ingest(&m, &mut self.sma, &self.pinned, &mut self.collapsed);
        self.metrics = m;
    }

    #[cfg(test)]
    pub fn update(&mut self, m: Metrics) {
        let was_paused = self.paused;
        self.paused = false;
        self.ingest(m);
        self.paused = was_paused;
        self.dirty = true;
    }

    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};

        if let KeyCode::Char(ch) = key.code {
            if normalize_shortcut_char(ch) == 'c' && key.modifiers.contains(KeyModifiers::CONTROL) {
                return true;
            }
            // Every other chord with Ctrl, Option-as-Meta or Cmd is not one
            // of macpow's keys, which are all plain. Taken for its letter,
            // Ctrl+X would open the SIGTERM prompt, Ctrl+Y confirm it and
            // Ctrl+R reset the session. (Shift is part of the character.)
            let chord = KeyModifiers::CONTROL
                | KeyModifiers::ALT
                | KeyModifiers::SUPER
                | KeyModifiers::HYPER
                | KeyModifiers::META;
            if key.modifiers.intersects(chord) {
                return false;
            }
        }

        if self.show_help {
            self.handle_help_key(key.code);
            return false;
        }

        if let Some(target) = self.confirm_kill.take() {
            if let KeyCode::Char(ch) = key.code {
                if normalize_shortcut_char(ch) == 'y' {
                    use crate::process_utils::SignalError;
                    let KillTarget {
                        pid,
                        start_abstime,
                        name,
                    } = target;
                    let toast = match crate::process_utils::send_sigterm(pid, start_abstime) {
                        Ok(()) => format!("Sent SIGTERM to {name} (pid {pid})"),
                        Err(SignalError::Gone) => {
                            format!("{name} (pid {pid}) has already exited: nothing sent")
                        }
                        Err(SignalError::NotPermitted) => {
                            format!("Not permitted to signal {name} (pid {pid})")
                        }
                        Err(SignalError::Os(errno)) => {
                            format!("Could not signal {name} (pid {pid}): errno {errno}")
                        }
                    };
                    self.set_toast(toast);
                    return false;
                }
            }
            self.dirty = true;
            return false;
        }

        if self.filter_editing {
            match key.code {
                KeyCode::Enter => {
                    self.filter_editing = false;
                    self.dirty = true;
                    return false;
                }
                KeyCode::Esc => {
                    self.filter_editing = false;
                    self.filter_query.clear();
                    self.sync_rows_cache(false);
                    self.dirty = true;
                    return false;
                }
                KeyCode::Backspace => {
                    self.filter_query.pop();
                    self.on_filter_query_edited();
                    self.dirty = true;
                    return false;
                }
                KeyCode::Char(ch) if !ch.is_control() => {
                    self.filter_query.push(ch);
                    self.on_filter_query_edited();
                    self.dirty = true;
                    return false;
                }
                KeyCode::Up
                | KeyCode::Down
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Tab
                | KeyCode::BackTab => {
                    // Fall through so navigation and ←/→ tree expand/collapse
                    // work seamlessly while filtering without leaving search!
                }
                _ => return false,
            }
        }

        if let KeyCode::Char(ch) = key.code {
            // The shortcut the character stands for decides, not the character
            // itself: the Hebrew layout types `/` with the Q key, and that key
            // is "quit" there, not "filter".
            let norm = normalize_shortcut_char(ch);
            if norm == '?' {
                self.open_help();
                return false;
            }
            if norm == '/' {
                self.filter_editing = true;
                self.dirty = true;
                return false;
            }
            match norm {
                'q' => return true,
                'k' => {
                    self.move_cursor(-1);
                    self.dirty = true;
                }
                'j' => {
                    self.move_cursor(1);
                    self.dirty = true;
                }
                'h' => {
                    self.collapse_or_parent();
                    self.sync_rows_cache(false);
                    self.dirty = true;
                }
                'l' => {
                    self.expand_or_child();
                    self.sync_rows_cache(false);
                    self.dirty = true;
                }
                'p' => {
                    self.toggle_pause();
                    self.dirty = true;
                }
                'r' => {
                    self.reset();
                    self.dirty = true;
                }
                'm' => {
                    self.switch_sw_mode(self.sw_mode.next());
                }
                '1' => {
                    self.switch_sw_mode(SoftwareMode::Power);
                }
                '2' => {
                    self.switch_sw_mode(SoftwareMode::Memory);
                }
                '3' => {
                    self.switch_sw_mode(SoftwareMode::Disk);
                }
                '4' => {
                    self.switch_sw_mode(SoftwareMode::Network);
                }
                '5' => {
                    self.switch_sw_mode(SoftwareMode::Wakeups);
                }
                's' => {
                    self.proc_slice = self.proc_slice.next();
                    self.dirty = true;
                }
                'g' => {
                    self.grouped = !self.grouped;
                    self.dirty = true;
                }
                'z' => {
                    self.quiet = !self.quiet;
                    self.dirty = true;
                }
                'y' => {
                    self.yank_session_report();
                }
                'w' => {
                    self.focus_selected_window();
                }
                'x' => {
                    self.prompt_kill_selected();
                }
                'a' => {
                    self.cycle_sma();
                    self.dirty = true;
                }
                'i' => {
                    self.cycle_latency();
                    self.dirty = true;
                }
                ' ' => {
                    self.toggle_pin();
                    self.dirty = true;
                }
                'u' => {
                    self.unpin_newest();
                }
                '-' => {
                    self.collapse_all();
                    self.dirty = true;
                }
                '+' | '=' => {
                    self.expand_all();
                    self.dirty = true;
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            // (With the help open, F1 is handled above and closes it.)
            KeyCode::F(1) => self.open_help(),
            KeyCode::Esc => {
                if !self.filter_query.is_empty() {
                    self.filter_query.clear();
                    self.dirty = true;
                } else {
                    return true;
                }
            }
            KeyCode::Tab => {
                self.switch_sw_mode(self.sw_mode.next());
            }
            KeyCode::BackTab => {
                self.switch_sw_mode(self.sw_mode.prev());
            }
            KeyCode::Up => {
                self.move_cursor(-1);
                self.dirty = true;
            }
            KeyCode::Down => {
                self.move_cursor(1);
                self.dirty = true;
            }
            KeyCode::Left => {
                self.collapse_or_parent();
                self.sync_rows_cache(false);
                self.dirty = true;
            }
            KeyCode::Right | KeyCode::Enter => {
                self.expand_or_child();
                self.sync_rows_cache(false);
                self.dirty = true;
            }
            KeyCode::Home => {
                self.cursor = cursor_target(&self.row_is_sep, 0, 0);
                self.preserve_scroll = false;
                self.sync_cursor_key();
                self.dirty = true;
            }
            KeyCode::End => {
                let last = self.row_is_sep.len().saturating_sub(1);
                self.cursor = cursor_target(&self.row_is_sep, last, 0);
                self.preserve_scroll = false;
                self.sync_cursor_key();
                self.dirty = true;
            }
            KeyCode::PageUp => {
                self.move_cursor(-10);
                self.dirty = true;
            }
            KeyCode::PageDown => {
                self.move_cursor(10);
                self.dirty = true;
            }
            _ => {}
        }
        false
    }

    /// A key while the help overlay is up. The overlay explains the row
    /// under the cursor, so the keys that move the cursor still do, and the
    /// overlay follows; the others belong to the overlay or do nothing.
    fn handle_help_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        // How far a page key scrolls the explain page.
        const PAGE: u16 = 10;
        let letter = match code {
            KeyCode::Char(ch) => Some(normalize_shortcut_char(ch)),
            _ => None,
        };
        match (code, letter) {
            (KeyCode::Esc | KeyCode::F(1) | KeyCode::Enter, _) | (_, Some('q' | '?')) => {
                self.show_help = false;
            }
            (KeyCode::Up, _) | (_, Some('k')) => {
                self.move_cursor(-1);
                self.help_scroll = 0;
            }
            (KeyCode::Down, _) | (_, Some('j')) => {
                self.move_cursor(1);
                self.help_scroll = 0;
            }
            (KeyCode::PageUp, _) => self.help_scroll = self.help_scroll.saturating_sub(PAGE),
            (KeyCode::PageDown, _) | (_, Some(' ')) => {
                self.help_scroll = (self.help_scroll + PAGE).min(self.help_max_scroll);
            }
            (KeyCode::Home, _) => self.help_scroll = 0,
            (KeyCode::End, _) => self.help_scroll = self.help_max_scroll,
            _ => return,
        }
        self.dirty = true;
    }

    /// Opens the help overlay on the page that explains the selected row, if
    /// the terminal has room for it. While the overlay is open most keys go
    /// to it, so opening one that cannot be drawn would leave a screen that
    /// looks as before and no longer responds.
    fn open_help(&mut self) {
        if help_overlay_fits(self.last_area) {
            self.show_help = true;
            self.help_scroll = 0;
            self.dirty = true;
        } else {
            let (w, h) = HELP_MIN_TERMINAL;
            self.set_toast(format!("Help needs a terminal of at least {w}×{h}"));
        }
    }

    fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if !self.paused {
            if let Some(m) = self.pending_metrics.take() {
                self.ingest(m);
            }
        }
    }

    pub fn selected_window_pid(&self) -> Option<i32> {
        let mut idx = self.cursor;
        for _ in 0..8 {
            if let Some(Some(wpid)) = self.row_window_pids_cache.get(idx).copied() {
                return Some(wpid);
            }
            let Some(Some(parent)) = self.row_parents_cache.get(idx).copied() else {
                break;
            };
            let Some(pidx) = self.row_keys_cache.iter().position(|k| *k == Some(parent)) else {
                break;
            };
            if pidx == idx {
                break;
            }
            idx = pidx;
        }
        None
    }

    fn focus_selected_window(&mut self) {
        let Some(wpid) = self.selected_window_pid() else {
            self.set_toast("Selected row has no application window");
            return;
        };
        match crate::process_power::focus_process_window(wpid) {
            Ok(name) => self.set_toast(format!("Switched to {name}")),
            Err(msg) => self.set_toast(msg),
        }
    }

    fn prompt_kill_selected(&mut self) {
        if self.paused {
            // The rows are those of the moment of pausing: the process under
            // the cursor may have exited since.
            self.set_toast("Paused: resume (p) to send SIGTERM to a process of the live list");
            return;
        }
        let Some(Some(pid)) = self.row_pids_cache.get(self.cursor).copied() else {
            self.set_toast("Select a single live process row to send SIGTERM");
            return;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            self.set_toast("Refusing to signal macpow or init");
            return;
        }
        let Some(start_abstime) = active_process_slice_source(&self.metrics)
            .iter()
            .find(|p| p.pid == pid && p.alive)
            .map(|p| p.start_abstime)
        else {
            self.set_toast(format!("pid {pid} has already exited"));
            return;
        };
        let raw_lbl = self
            .row_labels_cache
            .get(self.cursor)
            .cloned()
            .unwrap_or_else(|| format!("pid {pid}"));
        let short_name = raw_lbl
            .split(" (pid ")
            .next()
            .unwrap_or(&raw_lbl)
            .to_string();
        self.confirm_kill = Some(KillTarget {
            pid,
            start_abstime,
            name: short_name,
        });
        self.dirty = true;
    }

    pub fn format_session_report(&self) -> String {
        let m = &self.metrics;
        let s = &self.sma;
        let c = &m.cumulative;
        let b = &self.session.baseline;
        let elapsed = fmt_elapsed(self.session.started_at.elapsed());

        let sys_w = s.sys.get();
        let sys_wh = self.session.wh_diff(c.sys_wh, b.sys_wh);
        // Every figure is the one the tree shows for the same row: the
        // smoothed value, with the tree's sign and provenance prefix.
        let soc_w = s.soc_core.get();
        let soc_wh = self.session.wh_diff(c.cpu_wh, b.cpu_wh)
            + self.session.wh_diff(c.gpu_wh, b.gpu_wh)
            + self.session.wh_diff(c.ane_wh, b.ane_wh)
            + self.session.wh_diff(c.dram_wh, b.dram_wh)
            + self.session.wh_diff(c.gpu_sram_wh, b.gpu_sram_wh)
            + self.session.wh_diff(c.isp_wh, b.isp_wh)
            + self.session.wh_diff(c.media_wh, b.media_wh)
            + self.session.wh_diff(c.fabric_wh, b.fabric_wh);
        let disp_w = (if m.backlight_measured() {
            s.backlight.get()
        } else {
            s.display.get()
        }) + s.display_soc.get()
            + s.display_ext.get();
        let disp_wh = (if m.backlight_measured() {
            self.session.wh_diff(c.backlight_wh, b.backlight_wh)
        } else {
            self.session.wh_diff(c.display_est_wh, b.display_est_wh)
        }) + self.session.wh_diff(c.display_soc_wh, b.display_soc_wh)
            + self.session.wh_diff(c.display_ext_wh, b.display_ext_wh);
        let (_, ssd_measured) = m.effective_ssd_w();
        let ssd_w = s.ssd.get();
        let ssd_wh = if ssd_measured {
            self.session.wh_diff(c.ssd_smc_wh, b.ssd_smc_wh)
        } else {
            self.session.wh_diff(c.ssd_wh, b.ssd_wh)
        };
        let vrm_w = s.vrm_loss.get();
        let vrm_wh = self.session.vrm_loss_wh(m);
        let rail_5v_w = s.rail_5v.get();
        let rail_5v_wh = self.session.wh_diff(c.rail_5v_io_wh, b.rail_5v_io_wh);
        let periph_w = s.wifi.get() + s.bluetooth.get() + s.pcie.get() + accounted_usb_watts(m);

        let mut out = String::new();
        out.push_str(&format!(
            "# macpow Session Report — {} (elapsed {elapsed})\n",
            self.machine_name
        ));
        if m.dram_gb > 0 {
            out.push_str(&format!(
                "- Memory: {:.1} / {} GB (pressure: {})\n",
                m.mem_used_gb,
                m.dram_gb,
                m.mem_pressure.label()
            ));
        }
        if m.battery.present && m.battery.max_capacity > 0 {
            // Negative while the battery drains, as in the tree.
            let (_, flow_measured) = m.battery_flow_w();
            let batt_w = s.battery.get().abs();
            let batt_w = if m.battery_discharging() {
                -batt_w
            } else {
                batt_w
            } + 0.0;
            let batt_pfx = if flow_measured { "" } else { "≈" };
            out.push_str(&format!(
                "- Battery: {:.0}% ({batt_pfx}{:.2} W, health {:.1}%, {} cycles)\n",
                m.battery.percent, batt_w, m.battery.health_pct, m.battery.cycle_count
            ));
        }
        let soc_pfx = if m.soc.cpu_estimated { "≈" } else { "" };
        let disp_pfx = if m.backlight_measured() { "" } else { "≈" };
        let ssd_pfx = if ssd_measured { "" } else { "≈" };
        let (_, kbd_measured) = m.effective_keyboard_w();
        let r5_pfx = if (m.fans_all_measured() || s.fan_total.get() == 0.0)
            && (kbd_measured || s.keyboard.get() == 0.0)
        {
            ""
        } else {
            "≈"
        };
        // The USB share is the measured one (`accounted_usb_watts`).
        let periph_pfx = if (m.wifi_measured() || s.wifi.get() == 0.0) && s.bluetooth.get() == 0.0 {
            ""
        } else {
            "≈"
        };

        out.push_str(&format!(
            "- System Total: {:.3} W ({})\n",
            sys_w,
            fmt_wh(sys_wh).trim()
        ));
        out.push_str(&format!(
            "  - SoC: {soc_pfx}{:.3} W ({soc_pfx}{}) [CPU {soc_pfx}{:.2} W, GPU {:.2} W, ANE {:.2} W, DRAM {:.2} W]\n",
            soc_w,
            fmt_wh(soc_wh).trim(),
            s.cpu.get(),
            s.gpu.get(),
            s.ane.get(),
            s.dram.get()
        ));
        if vrm_w > 0.01 {
            out.push_str(&format!(
                "  - Power Regulators (VRM / PMIC): {:.3} W ({})\n",
                vrm_w,
                fmt_wh(vrm_wh).trim()
            ));
        }
        if rail_5v_w > 0.01 {
            out.push_str(&format!(
                "  - 5V System Rail (Retimers / IO): {r5_pfx}{:.3} W ({r5_pfx}{})\n",
                rail_5v_w,
                fmt_wh(rail_5v_wh).trim()
            ));
        }
        out.push_str(&format!(
            "  - Display: {disp_pfx}{:.3} W ({disp_pfx}{})\n",
            disp_w,
            fmt_wh(disp_wh).trim()
        ));
        out.push_str(&format!(
            "  - SSD: {ssd_pfx}{:.3} W ({ssd_pfx}{})\n",
            ssd_w,
            fmt_wh(ssd_wh).trim()
        ));
        out.push_str(&format!("  - Peripherals: {periph_pfx}{:.3} W\n", periph_w));

        let procs = active_process_slice_source(m);
        if !procs.is_empty() {
            out.push_str("- Top Processes:\n");
            let mut ranked: Vec<(&ProcessPower, f64)> = procs
                .iter()
                .map(|p| {
                    let base = self
                        .session
                        .proc_baseline
                        .get(&p.pid)
                        .copied()
                        .unwrap_or(0.0);
                    (p, (p.energy_mj - base).max(0.0))
                })
                .collect();
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (p, adj_mj) in ranked.into_iter().take(8) {
                // An exited process keeps its last footprint in the sample;
                // like the tree, report that it is gone and holds no memory.
                let (dead_tag, mem_bytes) = if p.alive {
                    ("", p.phys_mem_bytes as f64)
                } else {
                    (" [dead]", 0.0)
                };
                out.push_str(&format!(
                    "  - {} (pid {}){dead_tag}: {}, {}, RAM {}\n",
                    strip_control_chars(&p.name),
                    p.pid,
                    fmt_adaptive_power_est(p.power_w).trim(),
                    fmt_wh_est(adj_mj / 3600.0 / 1000.0).trim(),
                    human_bytes(mem_bytes)
                ));
            }
        }
        out
    }

    fn yank_session_report(&mut self) {
        let report = self.format_session_report();
        // pbcopy(1): "pbcopy and pbpaste use locale environment variables to
        // determine the encoding to be used for input [...] If an encoding
        // cannot be determined from the locale, the standard C encoding will
        // be used." The report is UTF-8 (`≈`, `—`), and a session started
        // by ssh or launchd may have no locale, so one is given here;
        // `LC_ALL` because it outranks whatever else is set. The wait is
        // bounded so that a `pbcopy` that hangs (no pasteboard server in
        // the session) cannot freeze the interface.
        let ok = crate::process_utils::feed_command_timeout(
            "/usr/bin/pbcopy",
            &[],
            &[("LC_ALL", "en_US.UTF-8")],
            report.as_bytes(),
            Duration::from_secs(2),
        );
        if ok {
            self.set_toast("Copied session report to clipboard");
        } else {
            self.set_toast("Clipboard copy unavailable");
        }
    }

    fn move_cursor(&mut self, delta: i32) {
        self.cursor = cursor_target(&self.row_is_sep, self.cursor, delta);
        self.preserve_scroll = false;
        self.sync_cursor_key();
    }

    fn scroll_wheel(&mut self, delta: i32) {
        if self.tree_vis_h > 0 && self.total_rows > self.tree_vis_h {
            let max_scroll = self.total_rows - self.tree_vis_h;
            self.tree_scroll =
                (self.tree_scroll as isize + delta as isize).clamp(0, max_scroll as isize) as usize;
        }
        self.cursor = cursor_target(&self.row_is_sep, self.cursor, delta);
        if self.tree_vis_h > 2 && self.total_rows > self.tree_vis_h {
            let lo = self
                .tree_scroll
                .saturating_add(usize::from(self.tree_scroll > 0));
            let hi =
                (self.tree_scroll + self.tree_vis_h - 1).min(self.total_rows.saturating_sub(1));
            if self.cursor < lo {
                self.cursor = cursor_target(&self.row_is_sep, lo, 0);
            } else if self.cursor > hi {
                self.cursor = cursor_target(&self.row_is_sep, hi, 0);
            }
        }
        self.preserve_scroll = true;
        self.sync_cursor_key();
    }

    fn resolve_owning_pid(&self, row_idx: usize) -> Option<i32> {
        let mut idx = row_idx;
        for _ in 0..6 {
            if let Some(Some(pid)) = self.row_pids_cache.get(idx).copied() {
                return Some(pid);
            }
            let Some(Some(parent)) = self.row_parents_cache.get(idx).copied() else {
                break;
            };
            let Some(pidx) = self.row_keys_cache.iter().position(|k| *k == Some(parent)) else {
                break;
            };
            if pidx == idx {
                break;
            }
            idx = pidx;
        }
        None
    }

    fn sync_cursor_key(&mut self) {
        self.cursor_key = self.row_keys_cache.get(self.cursor).copied().flatten();
        self.cursor_pid = self.resolve_owning_pid(self.cursor);
        self.cursor_row_pid = self.row_pids_cache.get(self.cursor).copied().flatten();
        self.cursor_root_pid = self
            .row_root_pids_cache
            .get(self.cursor)
            .copied()
            .flatten()
            .filter(|&rp| rp != 0);
        self.last_synced_cursor = self.cursor;
    }

    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        if self.show_help {
            match mouse.kind {
                MouseEventKind::Down(_) => self.show_help = false,
                MouseEventKind::ScrollUp => self.help_scroll = self.help_scroll.saturating_sub(3),
                MouseEventKind::ScrollDown => {
                    self.help_scroll = (self.help_scroll + 3).min(self.help_max_scroll);
                }
                _ => return,
            }
            self.dirty = true;
            return;
        }
        match mouse.kind {
            MouseEventKind::Up(MouseButton::Left) => {
                if self.dragging_chart_border {
                    self.dragging_chart_border = false;
                    self.dirty = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.dragging_chart_border && self.last_area.height > MIN_TREE_HEIGHT + 5 {
                    let footer_h = 1u16;
                    let max_chart_h = self
                        .last_area
                        .height
                        .saturating_sub(MIN_TREE_HEIGHT + footer_h);
                    let desired_total = self
                        .last_area
                        .height
                        .saturating_sub(footer_h)
                        .saturating_sub(mouse.row)
                        .clamp(4, max_chart_h.max(4));
                    let slots = self.active_chart_slots.max(1) as u16;
                    let new_slot_h = (desired_total / slots).clamp(4, (max_chart_h / slots).max(4));
                    if new_slot_h != self.chart_slot_height {
                        self.chart_slot_height = new_slot_h;
                        self.preserve_scroll = true;
                        self.dirty = true;
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let y = mouse.row;
                let x = mouse.column;
                if let Some(cy) = self.chart_top_y {
                    if y == cy || (cy > 0 && y == cy - 1) {
                        self.dragging_chart_border = true;
                        self.dirty = true;
                        return;
                    }
                }
                if let Some(&(_, _, _, clicked_mode)) = self
                    .sw_tab_hits
                    .iter()
                    .find(|&&(ty, xs, xe, _)| ty == y && x >= xs && x < xe)
                {
                    let on_sw_proc = self
                        .row_root_pids_cache
                        .get(self.cursor)
                        .copied()
                        .flatten()
                        .is_some();
                    if !on_sw_proc {
                        if let Some(pos) = self
                            .row_keys_cache
                            .iter()
                            .position(|k| *k == Some("sw_tabs"))
                        {
                            self.cursor = pos;
                            self.sync_cursor_key();
                        }
                    }
                    self.sw_mode = clicked_mode;
                    self.preserve_scroll = !on_sw_proc;
                    self.sync_rows_cache(false);
                    self.dirty = true;
                    return;
                }
                if y >= self.tree_data_y {
                    let vi = (y - self.tree_data_y) as usize;
                    if vi < self.tree_vis_h {
                        let target = if vi == 0 {
                            self.sticky_top_row.unwrap_or(self.tree_scroll)
                        } else {
                            self.tree_scroll + vi
                        };
                        if target < self.total_rows
                            && !self.row_is_sep.get(target).copied().unwrap_or(false)
                        {
                            let now = Instant::now();
                            let has_kids =
                                self.row_has_children.get(target).copied().unwrap_or(false);
                            let toggle_x = self.tree_x
                                + self.row_prefix_w.get(target).copied().unwrap_or(0)
                                + 2;
                            let on_disclosure = has_kids && mouse.column <= toggle_x;
                            let is_double_click = self.last_click.is_some_and(|(prev_row, t)| {
                                prev_row == target && now.duration_since(t) <= DOUBLE_CLICK_MAX
                            });

                            self.cursor = target;
                            self.preserve_scroll = true;
                            self.sync_cursor_key();
                            if on_disclosure || (has_kids && is_double_click) {
                                self.toggle_row_collapse(target);
                                self.last_click = None;
                            } else {
                                self.last_click = Some((target, now));
                            }
                            self.dirty = true;
                        }
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                self.scroll_wheel(-3);
                self.dirty = true;
            }
            MouseEventKind::ScrollDown => {
                self.scroll_wheel(3);
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn toggle_row_collapse(&mut self, row_idx: usize) {
        if let Some(Some(key)) = self.row_keys_cache.get(row_idx) {
            if self.collapsed.contains(key) {
                self.collapsed.remove(key);
            } else if self.row_has_children.get(row_idx).copied().unwrap_or(false) {
                self.collapsed.insert(*key);
            }
        }
    }

    fn toggle_pin(&mut self) {
        let target_key = self
            .row_chart_keys_cache
            .get(self.cursor)
            .copied()
            .flatten()
            .or_else(|| self.row_keys_cache.get(self.cursor).copied().flatten());
        let Some(key) = target_key else {
            return;
        };
        if let Some(pos) = self.pinned.iter().position(|&k| k == key) {
            self.pinned.remove(pos);
        } else if self.session.has_chart_series(key) {
            self.pinned.push(key);
        } else {
            // A row without a series (a Bluetooth accessory, a placeholder)
            // would be pinned as a chart of 0 W that never changes.
            self.set_toast("This row has no chart to pin");
        }
    }

    /// Unpins the chart that was pinned last. `Space` unpins the chart of
    /// the row under the cursor, which is no help once that row is gone
    /// (its process has exited, or it is hidden by a filter or quiet mode).
    fn unpin_newest(&mut self) {
        match self.pinned.pop() {
            Some(key) => {
                let label = self.session.labels.get(key).map_or(key, String::as_str);
                self.set_toast(format!("Unpinned {label}"));
            }
            None => self.set_toast("No pinned chart"),
        }
    }

    fn collapse_or_parent(&mut self) {
        if self.row_keys_cache.get(self.cursor).copied().flatten() == Some("sw_tabs") {
            self.sw_mode = self.sw_mode.prev();
            return;
        }
        if let Some(Some(key)) = self.row_keys_cache.get(self.cursor) {
            let has_kids = self
                .row_has_children
                .get(self.cursor)
                .copied()
                .unwrap_or(false);
            if has_kids && !self.collapsed.contains(key) {
                self.collapsed.insert(*key);
                return;
            }
        }
        if let Some(Some(parent)) = self.row_parents_cache.get(self.cursor) {
            if let Some(pos) = self.row_keys_cache.iter().position(|k| *k == Some(*parent)) {
                self.cursor = pos;
                self.preserve_scroll = false;
                self.sync_cursor_key();
            }
        }
    }

    fn expand_or_child(&mut self) {
        if self.row_keys_cache.get(self.cursor).copied().flatten() == Some("sw_tabs") {
            self.sw_mode = self.sw_mode.next();
            return;
        }
        if let Some(Some(key)) = self.row_keys_cache.get(self.cursor) {
            let has_kids = self
                .row_has_children
                .get(self.cursor)
                .copied()
                .unwrap_or(false);
            if has_kids && self.collapsed.remove(key) {
                return;
            }
            if let Some(pos) = self
                .row_parents_cache
                .iter()
                .enumerate()
                .skip(self.cursor + 1)
                .find(|(_, p)| **p == Some(*key))
                .map(|(i, _)| i)
            {
                self.cursor = pos;
                self.preserve_scroll = false;
                self.sync_cursor_key();
            }
        }
    }

    fn collapse_all(&mut self) {
        for (i, k) in self.row_keys_cache.iter().enumerate() {
            if let Some(key) = k {
                if *key != "system" && self.row_has_children.get(i).copied().unwrap_or(false) {
                    self.collapsed.insert(*key);
                }
            }
        }
    }

    fn expand_all(&mut self) {
        for _ in 0..5 {
            self.collapsed.clear();
            self.sync_rows_cache(false);
        }
        self.collapsed.clear();
    }

    fn reset(&mut self) {
        // The session starts over at the moment the key is pressed. While
        // paused that is the latest sample received, not the one on screen:
        // counting from the frozen sample would put everything that happened
        // during the pause into the new session.
        let latest = self.pending_metrics.as_ref().unwrap_or(&self.metrics);
        self.session.reset(latest);
        self.cursor_pid = None;
        self.cursor_row_pid = None;
        self.cursor_root_pid = None;
        self.set_toast("Session totals and timer reset");
    }

    fn cycle_sma(&mut self) {
        self.sma_window = match self.sma_window {
            0 => 5,
            5 => 10,
            _ => 0,
        };
        self.sma.set_all_windows(self.sma_window as f64);
    }

    fn cycle_latency(&mut self) {
        self.interval_ms = Self::next_refresh_ms(self.sampling_interval_ms, self.interval_ms);
    }

    pub fn next_refresh_ms(sampling_ms: u64, current_ms: u64) -> u64 {
        if current_ms >= sampling_ms * 8 {
            sampling_ms
        } else {
            current_ms * 2
        }
    }

    pub fn refresh_interval(&self) -> Duration {
        Duration::from_millis(self.interval_ms)
    }

    fn chart_keys(&self, cursor_key: Option<&'static str>) -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = Vec::new();
        if let Some(ck) = cursor_key {
            if !self.pinned.contains(&ck) && self.session.has_chart_series(ck) {
                keys.push(ck);
            }
        }
        for &pk in self.pinned.iter().rev() {
            keys.push(pk);
        }
        keys
    }

    fn switch_sw_mode(&mut self, mode: SoftwareMode) {
        self.sw_mode = mode;
        self.preserve_scroll = false;
        self.sync_rows_cache(false);
        self.dirty = true;
    }

    fn on_filter_query_edited(&mut self) {
        if !self.filter_query.trim().is_empty() {
            self.collapsed.remove("software");
            self.sync_rows_cache(true);
        } else {
            self.sync_rows_cache(false);
        }
    }

    fn compute_rows_sig(&self) -> RowsCacheSig {
        let mut xor_acc = 0usize;
        let mut sum_acc = 0usize;
        for &k in &self.collapsed {
            let h = (k.as_ptr() as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ k.len();
            xor_acc ^= h;
            sum_acc = sum_acc.wrapping_add(h);
        }
        let (sig_keep_pid, sig_keep_root_pid) = if self.has_forced_kept_row {
            (self.cursor_pid, self.cursor_root_pid)
        } else {
            (None, None)
        };
        RowsCacheSig {
            gen_seq: self.session.gen_seq(),
            sma_window: self.sma_window,
            sw_mode: self.sw_mode,
            proc_slice: self.proc_slice,
            grouped: self.grouped,
            quiet: self.quiet,
            filter_query: self.filter_query.clone(),
            keep_pid: sig_keep_pid,
            keep_root_pid: sig_keep_root_pid,
            collapsed_len: self.collapsed.len(),
            collapsed_xor: xor_acc,
            collapsed_sum: sum_acc,
            pinned: self.pinned.clone(),
            machine_name: self.machine_name.clone(),
        }
    }

    fn sync_rows_cache(&mut self, snap_to_software_match: bool) {
        if self.cursor != self.last_synced_cursor {
            self.sync_cursor_key();
        }
        if !snap_to_software_match {
            let sig = self.compute_rows_sig();
            if self.rows_cache_sig.as_ref() == Some(&sig) {
                return;
            }
        }
        self.rebuild_visible_rows(snap_to_software_match);
    }

    fn rebuild_visible_rows(&mut self, snap_to_software_match: bool) {
        if self.cursor != self.last_synced_cursor {
            self.sync_cursor_key();
        }
        let view_cfg = ViewConfig {
            sw_mode: self.sw_mode,
            proc_slice: self.proc_slice,
            grouped: self.grouped,
            quiet: self.quiet,
            filter: &self.filter_query,
            machine_name: &self.machine_name,
            keep_pid: self.cursor_pid,
            keep_root_pid: self.cursor_root_pid,
        };
        // A pinned chart keeps showing its row's value, provenance and
        // inspector line while the row sits under a folded parent, and a
        // sub-folder's series is only fed while its row is built. So the
        // folded rows above a pinned chart are opened for the build, and what
        // that adds to the tree is taken out of it again.
        let mut opened_for_pins: Vec<&'static str> = Vec::new();
        for &pin in &self.pinned {
            for key in self.session.folded_ancestors(pin, &self.collapsed) {
                if !opened_for_pins.contains(&key) {
                    opened_for_pins.push(key);
                }
            }
        }
        for key in &opened_for_pins {
            self.collapsed.remove(key);
        }
        let (mut rows, forced_keep_used) = build_visible_rows(
            &self.metrics,
            &self.sma,
            &mut self.session,
            &mut self.collapsed,
            &self.pinned,
            &view_cfg,
        );
        self.collapsed.extend(opened_for_pins.iter().copied());
        // The labels are what chart titles show: take them from every row
        // that was built, including those about to leave the tree again.
        for r in &rows {
            if let Some(key) = r.key {
                if !r.label.is_empty()
                    && self.session.labels.get(key).map(String::as_str) != Some(r.label.as_str())
                {
                    let cleaned = strip_control_chars(&r.label);
                    if self.session.labels.get(key).map(String::as_str) != Some(cleaned.as_str()) {
                        self.session.labels.insert(key, cleaned);
                    }
                }
            }
        }
        drop_rows_under(&mut rows, &opened_for_pins);
        self.has_forced_kept_row = forced_keep_used;
        self.total_rows = rows.len();

        let prev_key = self
            .cursor_key
            .or_else(|| self.row_keys_cache.get(self.cursor).copied().flatten());
        let prev_pid = self.cursor_pid;
        let prev_row_pid = self.cursor_row_pid;
        let prev_root_pid = self.cursor_root_pid;

        self.row_keys_cache.clear();
        self.row_chart_keys_cache.clear();
        self.row_parents_cache.clear();
        self.row_pids_cache.clear();
        self.row_window_pids_cache.clear();
        self.row_root_pids_cache.clear();
        self.row_labels_cache.clear();
        self.row_has_children.clear();
        self.row_prefix_w.clear();
        self.row_is_sep.clear();
        for r in &rows {
            self.row_keys_cache.push(r.key);
            self.row_chart_keys_cache.push(r.chart_key.or(r.key));
            self.row_parents_cache.push(r.parent);
            self.row_pids_cache.push(r.pid);
            self.row_window_pids_cache.push(r.window_pid);
            self.row_root_pids_cache.push(r.root_pid);
            self.row_labels_cache.push(r.label.clone());
            self.row_has_children.push(r.has_children);
            self.row_prefix_w.push(r.prefix.width() as u16);
            self.row_is_sep.push(r.is_sep);
        }

        let row_of_pid = |pid: i32| self.row_pids_cache.iter().position(|p| *p == Some(pid));
        let row_of_key =
            |key: &'static str| self.row_keys_cache.iter().position(|k| *k == Some(key));
        let restored = match prev_row_pid {
            // The row of one process is found by its pid. Its key is tried
            // only while the key is still that process's (it has just
            // exited, and its row stays for a while as `[dead]`). Later the
            // key is handed to the next process that needs a row, and the
            // cursor would follow it onto a process the user never selected.
            Some(pid) => row_of_pid(pid).or_else(|| {
                self.session
                    .proc_key_of(pid)
                    .filter(|key| Some(*key) == prev_key)
                    .and_then(row_of_key)
            }),
            // Every other row (hardware, tabs, folders, the parts of a
            // process) is found by its key, then by the process it is under.
            None => prev_key
                .and_then(row_of_key)
                .or_else(|| prev_pid.and_then(row_of_pid)),
        }
        .or_else(|| {
            prev_root_pid
                .filter(|&rp| rp != 0)
                .and_then(|rp| self.row_root_pids_cache.iter().position(|r| *r == Some(rp)))
        });
        if let Some(pos) = restored {
            self.cursor = pos;
        }
        let mut snapped_to_match = false;
        if snap_to_software_match && !self.filter_query.trim().is_empty() {
            if let Some(sw_idx) = self
                .row_keys_cache
                .iter()
                .position(|k| *k == Some("software"))
            {
                if self.cursor <= sw_idx || restored.is_none() {
                    if let Some(first_match) = (sw_idx + 1..self.total_rows)
                        .find(|&i| !self.row_is_sep[i] && self.row_keys_cache[i].is_some())
                    {
                        self.cursor = first_match;
                        self.preserve_scroll = false;
                        snapped_to_match = true;
                    }
                }
            }
        }
        let clamped = cursor_target(
            &self.row_is_sep,
            self.cursor.min(self.total_rows.saturating_sub(1)),
            0,
        );
        let clamped_moved = clamped != self.cursor;
        self.cursor = clamped;
        if restored.is_none() || snapped_to_match || clamped_moved {
            self.sync_cursor_key();
        } else {
            self.last_synced_cursor = self.cursor;
        }

        self.cached_rows = rows;
        self.rows_cache_sig = Some(self.compute_rows_sig());
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        self.session.adapt_history_cap(area.width as usize);
        self.sync_rows_cache(false);

        let cursor_chart_key = self
            .row_chart_keys_cache
            .get(self.cursor)
            .copied()
            .flatten()
            .or_else(|| {
                let parent = self.row_parents_cache.get(self.cursor).copied().flatten()?;
                self.row_keys_cache
                    .iter()
                    .position(|k| *k == Some(parent))
                    .and_then(|idx| self.row_chart_keys_cache.get(idx).copied().flatten())
                    .or(Some(parent))
            });
        let chart_keys = self.chart_keys(cursor_chart_key);

        let max_chart_h = area.height.saturating_sub(MIN_TREE_HEIGHT + 1);
        let eff_slot_h = self.chart_slot_height.clamp(4, max_chart_h.max(4));
        let max_slots = (max_chart_h / eff_slot_h) as usize;
        let chart_slots = if max_slots == 0 {
            0
        } else {
            chart_keys.len().min(max_slots)
        };
        let chart_h = chart_slots as u16 * eff_slot_h;

        let footer_h = area.height.min(1);
        let chart_h = chart_h.min(area.height.saturating_sub(footer_h));
        let tree_h = area.height.saturating_sub(chart_h + footer_h);

        let tree_area = Rect::new(area.x, area.y, area.width, tree_h);
        let chart_area = Rect::new(area.x, area.y + tree_h, area.width, chart_h);
        let footer_area = Rect::new(area.x, area.y + tree_h + chart_h, area.width, footer_h);

        self.last_area = area;
        self.active_chart_slots = chart_slots;
        self.chart_top_y = if chart_h > 0 {
            Some(chart_area.y)
        } else {
            None
        };

        let badges = HeaderBadges {
            paused: self.paused,
            quiet: self.quiet,
            filter: &self.filter_query,
            thermal: self.metrics.thermal_pressure,
        };
        let vp = draw_tree_buf(
            f,
            tree_area,
            &TreeRenderView {
                rows: &self.cached_rows,
                cursor: self.cursor,
                prev_scroll: self.tree_scroll,
                preserve_scroll: self.preserve_scroll,
                collapsed: &self.collapsed,
                session: &self.session,
                badges: &badges,
            },
        );
        self.tree_x = vp.tree_x;
        self.tree_data_y = vp.data_y;
        self.tree_scroll = vp.scroll;
        self.tree_vis_h = vp.vis_h;
        self.sticky_top_row = vp.sticky_top_row;
        self.preserve_scroll = true;
        self.sw_tab_hits = vp.sw_tab_hits;

        if chart_h > 0 {
            draw_charts(
                f,
                chart_area,
                &chart_keys,
                &self.pinned,
                &self.session,
                eff_slot_h,
                self.dragging_chart_border,
            );
        }

        let prompt = if self.filter_editing {
            FooterPrompt::FilterInput {
                query: &self.filter_query,
            }
        } else if let Some(ref target) = self.confirm_kill {
            FooterPrompt::ConfirmKill {
                pid: target.pid,
                name: &target.name,
            }
        } else {
            let active_toast = self
                .toast
                .as_ref()
                .filter(|(_, t)| t.elapsed() < TOAST_DURATION)
                .map(|(s, _)| s.as_str());
            FooterPrompt::Normal {
                sma_window: self.sma_window,
                interval_ms: self.interval_ms,
                sw_mode: self.sw_mode,
                proc_slice: self.proc_slice,
                grouped: self.grouped,
                paused: self.paused,
                toast: active_toast,
            }
        };
        draw_footer(f, footer_area, &prompt);

        if self.show_help && !help_overlay_fits(area) {
            // The terminal was made too small for the overlay while it was
            // open: leave help rather than swallow keys behind a screen that
            // shows no sign of it.
            self.show_help = false;
        }
        if self.show_help {
            let explanation = explain(&ExplainInput {
                rows: &self.cached_rows,
                cursor: self.cursor,
                metrics: &self.metrics,
                inspector: &self.session.inspector_by_key,
            });
            self.help_max_scroll = draw_help_overlay(
                f,
                area,
                &HelpView {
                    explanation: &explanation,
                    scroll: self.help_scroll,
                },
            );
            // (A shorter text after the cursor moved, or a larger terminal.)
            self.help_scroll = self.help_scroll.min(self.help_max_scroll);
        }
    }
}

pub fn cursor_target(is_sep: &[bool], cursor: usize, delta: i32) -> usize {
    let Some(max) = is_sep.len().checked_sub(1) else {
        return 0;
    };
    let start = (cursor as i64 + i64::from(delta)).clamp(0, max as i64) as usize;
    let usable = |i: &usize| !is_sep[*i];
    let up = || (0..=start).rev().find(usable);
    let down = || (start..=max).find(usable);
    let row = if delta < 0 {
        up().or_else(down)
    } else {
        down().or_else(up)
    };
    row.unwrap_or(start)
}

fn read_machine_name() -> String {
    let read = |name: &str| {
        crate::topology::sysctl_string(name)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let chip = read("machdep.cpu.brand_string");
    let model = read("hw.model");
    match (chip, model) {
        (Some(c), Some(m)) => format!("{c} ({m})"),
        (Some(c), None) => c,
        (None, Some(m)) => m,
        _ => "Mac".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::{soc_core_watts, usb_key, HistoryBuf};
    use crate::ui::temp_map::{group_sensor_suffixes, selected_cpu_core_temps, suffix_to_base62};
    use crate::ui::tree::{split_usage_by_tier, tier_label};
    use std::process::{Command, Stdio};

    fn cpu_sensor(key: &str, temp: f32) -> TempSensor {
        TempSensor {
            key: key.to_string(),
            category: "CPU".to_string(),
            value_celsius: temp,
            stale: false,
        }
    }

    fn render_screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    #[test]
    fn cursor_never_rests_on_a_separator() {
        let sep = [true, false, false, true, false];
        assert_eq!(cursor_target(&sep, 1, -1), 1);
        assert_eq!(cursor_target(&sep, 4, -10), 1);
        assert_eq!(cursor_target(&sep, 0, 0), 1);
        assert_eq!(cursor_target(&sep, 2, 1), 4);
        assert_eq!(cursor_target(&sep, 4, -1), 2);
        assert_eq!(cursor_target(&sep, 2, 10), 4);
        assert_eq!(cursor_target(&[false, false, true], 0, 5), 1);
        assert_eq!(cursor_target(&[], 3, -1), 0);
        assert_eq!(cursor_target(&[true], 0, 1), 0);
    }

    #[test]
    fn home_and_the_wheel_skip_the_top_separator() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
        let mut app = App::new(250);
        app.row_is_sep = vec![true, false, false, false, false];
        app.total_rows = app.row_is_sep.len();
        app.cursor = 3;
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.cursor, 1);
        app.cursor = 2;
        let wheel = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(wheel(MouseEventKind::ScrollUp));
        assert_eq!(app.cursor, 1);
        app.handle_mouse(wheel(MouseEventKind::ScrollDown));
        assert_eq!(app.cursor, 4);
    }

    #[test]
    fn mouse_move_does_not_mark_screen_dirty() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let mut app = App::new(250);
        assert!(app.take_dirty(), "initial frame starts dirty");
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert!(!app.take_dirty(), "mouse hover must not trigger redraws");
    }

    #[test]
    fn cyrillic_and_uppercase_shortcuts_work_without_switching_layout() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = App::new(250);
        app.handle_key(KeyEvent::new(KeyCode::Char('ф'), KeyModifiers::NONE));
        assert_eq!(app.sma_window, 5);
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(app.sma_window, 10);

        assert_eq!(app.proc_slice, ProcessSlice::Cumulative);
        app.handle_key(KeyEvent::new(KeyCode::Char('ы'), KeyModifiers::NONE));
        assert_eq!(app.proc_slice, ProcessSlice::Power);
        app.handle_key(KeyEvent::new(KeyCode::Char('ы'), KeyModifiers::NONE));
        assert_eq!(app.proc_slice, ProcessSlice::Name);
        app.handle_key(KeyEvent::new(KeyCode::Char('ы'), KeyModifiers::NONE));
        assert_eq!(app.proc_slice, ProcessSlice::Cumulative);

        app.handle_key(KeyEvent::new(KeyCode::Char('ш'), KeyModifiers::NONE));
        assert_eq!(app.interval_ms, 500);

        assert!(app.handle_key(KeyEvent::new(KeyCode::Char('й'), KeyModifiers::NONE)));
    }

    #[test]
    fn vim_l_expands_collapsed_parent_symmetrically_with_h() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = App::new(250);
        app.update(Metrics::default());
        render_screen(&mut app, 100, 35);

        assert!(!app.collapsed.contains("system"));
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert!(app.collapsed.contains("system"));
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(!app.collapsed.contains("system"));
    }

    #[test]
    fn display_ext_is_counted_once_and_soc_excludes_relocated_rails() {
        let mut m = Metrics::default();
        m.soc.cpu_w = 4.0;
        m.soc.gpu_w = 2.0;
        m.soc.display_soc_w = 0.5;
        m.soc.display_ext_w = 1.5;
        m.soc.pcie_w = 0.8;
        m.soc.compute_total();
        m.backlight_power_w = 3.0;

        assert!((soc_core_watts(&m.soc) - 6.0).abs() < 1e-6);

        let mut app = App::new(250);
        app.ingest(m);
        let disp_w =
            app.sma.backlight.get() + app.sma.display_soc.get() + app.sma.display_ext.get();
        assert!((disp_w - 5.0).abs() < 1e-6, "got {disp_w}");
        assert!((app.sma.soc_core.get() - 6.0).abs() < 1e-6);
    }

    #[test]
    fn adaptive_power_switches_to_watts_at_one_watt() {
        assert_eq!(fmt_adaptive_power(0.0425), "  42.5 mW");
        assert_eq!(fmt_adaptive_power(0.95), " 950.0 mW");
        assert_eq!(fmt_adaptive_power(1.25), "  1.250 W");
        assert_eq!(fmt_adaptive_power(12.4), " 12.400 W");
    }

    #[test]
    fn pinning_many_charts_never_starves_tree_viewport() {
        let mut app = App::new(250);
        app.update(Metrics::default());
        app.pinned = vec!["system", "soc", "ssd", "display", "keyboard", "audio"];

        render_screen(&mut app, 100, 24);
        assert!(
            app.tree_vis_h >= (MIN_TREE_HEIGHT - 3) as usize,
            "tree_vis_h was starved to {}",
            app.tree_vis_h
        );
    }

    #[test]
    fn power_axis_labels_fit_the_axis_column() {
        assert_eq!(fmt_axis_power(50.0), "50.0W");
        assert_eq!(fmt_axis_power(2.5), "2.5W");
        assert_eq!(fmt_axis_power(0.5), "500mW");
        assert_eq!(fmt_axis_power(0.025), "25.0mW");
        assert_eq!(fmt_axis_power(0.0005), "0.50mW");
        assert_eq!(fmt_axis_power(0.0), "0mW");
        for max in [0.0, 0.00005, 0.0007, 0.03, 0.4, 3.0, 21.7, 150.0, 200.0] {
            let top = nice_scale(max);
            for v in [top, top / 2.0] {
                let label = fmt_axis_power(v);
                assert!(label.chars().count() <= 6, "{v} W -> {label:?}");
            }
        }
        for max_bps in [0.0, 500.0, 48_000.0, 1_095_680.0, 85e6, 3.2e9] {
            let top = nice_rate_scale(max_bps);
            for v in [top, top / 2.0, 0.0] {
                let label = fmt_axis_rate(v);
                assert!(
                    label.chars().count() <= 6 && !label.contains('…'),
                    "{v} B/s -> {label:?}"
                );
            }
        }
    }

    #[test]
    fn short_preset_name_strips_parenthesised_variant() {
        assert_eq!(
            short_preset_name("Apple XDR Display (P3-1600 nits)"),
            "Apple XDR Display"
        );
        assert_eq!(
            short_preset_name("Apple Display (P3-600 nits)"),
            "Apple Display"
        );
        assert_eq!(short_preset_name("HDR Video (P3-ST 2084)"), "HDR Video");
        assert_eq!(short_preset_name("Custom Preset"), "Custom Preset");
        assert_eq!(short_preset_name(""), "");
    }

    const B62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    fn b62(idx: usize) -> char {
        B62[idx] as char
    }

    const TRIPLET_STARTS: &[usize] = &[4, 12, 20, 27, 30, 36, 42, 48, 56, 60];

    fn make_triplet(bank: &str, triplet_idx: usize, peak_temp: f32) -> Vec<TempSensor> {
        let start = TRIPLET_STARTS[triplet_idx];
        (0..3)
            .map(|offset| {
                let suffix = b62(start + offset);
                let temp = peak_temp - (2 - offset) as f32 * 5.0;
                cpu_sensor(&format!("{bank}{suffix}"), temp)
            })
            .collect()
    }

    #[test]
    fn usage_follows_device_tree_tiers_not_cpu_order() {
        let usage: Vec<f32> = (0..18).map(|i| i as f32).collect();
        let mut high = vec![false; 12];
        high.extend([true; 6]);
        let (low, top) = split_usage_by_tier(&usage, &high, 12, 6);
        assert_eq!(low, (0..12).map(|i| i as f32).collect::<Vec<_>>());
        assert_eq!(top, (12..18).map(|i| i as f32).collect::<Vec<_>>());

        let usage = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let high = [false, false, true, true, true, true];
        let (low, top) = split_usage_by_tier(&usage, &high, 2, 4);
        assert_eq!(low, vec![1.0, 2.0]);
        assert_eq!(top, vec![3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn usage_falls_back_when_topology_does_not_match() {
        let usage = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        for high in [vec![], vec![true; 6], vec![false, true]] {
            let (low, top) = split_usage_by_tier(&usage, &high, 2, 4);
            assert_eq!(top, vec![1.0, 2.0, 3.0, 4.0]);
            assert_eq!(low, vec![5.0, 6.0]);
        }
    }

    #[test]
    fn tier_labels_use_marketing_initials() {
        assert_eq!(tier_label(Some("Efficiency"), "E"), "E-Cores");
        assert_eq!(tier_label(Some("Performance"), "P"), "P-Cores");
        assert_eq!(tier_label(Some("Super"), "P"), "S-Cores");
        assert_eq!(tier_label(Some("Efficiency+Performance"), "E"), "E+P-Cores");
        assert_eq!(tier_label(None, "E"), "E-Cores");
        assert_eq!(tier_label(Some(""), "P"), "P-Cores");
    }

    #[test]
    fn base62_conversion() {
        assert_eq!(suffix_to_base62('0'), Some(0));
        assert_eq!(suffix_to_base62('9'), Some(9));
        assert_eq!(suffix_to_base62('A'), Some(10));
        assert_eq!(suffix_to_base62('Z'), Some(35));
        assert_eq!(suffix_to_base62('a'), Some(36));
        assert_eq!(suffix_to_base62('z'), Some(61));
        assert_eq!(suffix_to_base62('!'), None);
    }

    #[test]
    fn groups_triplets_by_base62_gap() {
        let pairs = vec![
            ('4', 10.0),
            ('5', 15.0),
            ('6', 20.0),
            ('C', 30.0),
            ('D', 35.0),
            ('E', 40.0),
            ('K', 50.0),
            ('L', 55.0),
            ('M', 60.0),
        ];
        let result: Vec<f32> = group_sensor_suffixes(&pairs, &[])
            .iter()
            .map(|(v, _)| *v)
            .collect();
        assert_eq!(result, vec![20.0, 40.0, 60.0]);
    }

    #[test]
    fn groups_consecutive_mega_group_into_triplets() {
        let pairs = vec![
            ('R', 10.0),
            ('S', 20.0),
            ('T', 30.0),
            ('U', 40.0),
            ('V', 50.0),
            ('W', 60.0),
        ];
        let result: Vec<f32> = group_sensor_suffixes(&pairs, &[])
            .iter()
            .map(|(v, _)| *v)
            .collect();
        assert_eq!(result, vec![30.0, 60.0]);
    }

    #[test]
    fn handles_9_to_a_base62_continuity() {
        let pairs = vec![('9', 10.0), ('A', 20.0), ('B', 30.0)];
        let result: Vec<f32> = group_sensor_suffixes(&pairs, &[])
            .iter()
            .map(|(v, _)| *v)
            .collect();
        assert_eq!(result, vec![30.0]);
    }

    #[test]
    fn stale_flag_propagated_through_grouping() {
        let pairs = vec![
            ('4', 10.0),
            ('5', 15.0),
            ('6', 20.0),
            ('C', 30.0),
            ('D', 35.0),
            ('E', 40.0),
        ];
        let result = group_sensor_suffixes(&pairs, &['5']);
        assert_eq!(result, vec![(20.0, true), (40.0, false)]);
    }

    fn vals(temps: &[(f32, bool)]) -> Vec<f32> {
        temps.iter().map(|(v, _)| *v).collect()
    }

    #[test]
    fn selects_modern_cpu_core_temps() {
        let mut temps = vec![
            cpu_sensor("Tex2", 42.0),
            cpu_sensor("Tex0", 40.0),
            cpu_sensor("Tex3", 43.0),
            cpu_sensor("Tex1", 41.0),
        ];
        for (i, base) in [50.0, 55.0, 60.0, 65.0].into_iter().enumerate() {
            temps.extend(make_triplet("Tp1", i, base));
        }
        for (i, base) in [70.0, 71.0, 72.0, 73.0, 74.0, 75.0].into_iter().enumerate() {
            temps.extend(make_triplet("Tp2", i, base));
        }

        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 4, 10);
        assert_eq!(vals(&e_temps), vec![40.0, 41.0, 42.0, 43.0]);
        assert_eq!(
            vals(&p_temps),
            vec![50.0, 55.0, 60.0, 65.0, 70.0, 71.0, 72.0, 73.0, 74.0, 75.0]
        );
    }

    /// The `Te`/`Tp` sensors of a Mac18,1 (M6) under an all-core load.
    #[test]
    fn m6_cores_show_the_hottest_probe_of_their_type() {
        let mut temps: Vec<_> = [
            ("Te07", 75.9),
            ("Te08", 74.7),
            ("Te09", 76.2),
            ("Te0c", 74.6),
            ("Te0e", 75.6),
            ("Te0f", 75.0),
            ("Te0g", 75.0),
            ("Te0h", 76.2),
            ("Te0i", 75.3),
            ("Tp05", 87.5),
            ("Tp07", 94.5),
            ("Tp09", 94.4),
            ("Tp0A", 78.2),
            ("Tp0E", 86.4),
            ("Tp0G", 83.9),
            ("Tp0I", 88.5),
            ("Tp0L", 89.9),
            ("Tp0b", 87.9),
            ("Tp0d", 88.1),
            ("Tp0g", 97.3),
            ("Tp0j", 97.1),
            ("Tp0m", 89.7),
            ("Tp0o", 75.3),
            ("Tp0r", 73.9),
        ]
        .into_iter()
        .map(|(key, value)| cpu_sensor(key, value))
        .collect();
        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 6, 6);
        assert_eq!(vals(&e_temps), vec![76.2; 6]);
        assert_eq!(vals(&p_temps), vec![97.3, 97.3, 89.9, 89.9, 89.9, 89.9]);

        // Another layout keeps the generic mapping.
        temps.retain(|t| t.key != "Tp0g");
        let (_, p_temps) = selected_cpu_core_temps(&temps, 6, 6);
        assert_ne!(vals(&p_temps)[..2], [97.3, 97.3]);
    }

    #[test]
    fn falls_back_to_legacy_tp0_mapping() {
        let temps: Vec<_> = (0..14)
            .map(|idx| cpu_sensor(&format!("Tp0{}", b62(idx)), 35.0 + idx as f32))
            .collect();
        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 4, 10);
        assert_eq!(vals(&e_temps), vec![35.0, 36.0, 37.0, 38.0]);
        assert_eq!(
            vals(&p_temps),
            vec![39.0, 40.0, 41.0, 42.0, 43.0, 44.0, 45.0, 46.0, 47.0, 48.0]
        );
    }

    #[test]
    fn selects_quad_die_extreme_core_temps_across_base62_banks() {
        // 4 dies × (2 E-cores + 2 P-cores) using banks '0'/'1' (die 0), '5'/'6' (die 1),
        // 'A'/'B' (die 2), 'F'/'G' (die 3):
        let mut temps = Vec::new();
        for (die, (eb, pb)) in [('0', '1'), ('5', '6'), ('A', 'B'), ('F', 'G')]
            .into_iter()
            .enumerate()
        {
            let base = 40.0 + (die as f32) * 10.0;
            temps.push(cpu_sensor(&format!("Te{eb}0"), base));
            temps.push(cpu_sensor(&format!("Te{eb}1"), base + 1.0));
            temps.extend(make_triplet(&format!("Tp{pb}"), 0, base + 5.0));
            temps.extend(make_triplet(&format!("Tp{pb}"), 1, base + 6.0));
        }
        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 8, 8);
        assert_eq!(
            vals(&e_temps),
            vec![40.0, 41.0, 50.0, 51.0, 60.0, 61.0, 70.0, 71.0]
        );
        assert_eq!(
            vals(&p_temps),
            vec![45.0, 46.0, 55.0, 56.0, 65.0, 66.0, 75.0, 76.0]
        );
    }

    #[test]
    fn ignores_flat_placeholder_tp0_bank() {
        let temps: Vec<_> = (0..40)
            .map(|idx| cpu_sensor(&format!("Tp0{}", b62(idx)), 40.0))
            .collect();
        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 4, 10);
        assert!(e_temps.is_empty());
        assert!(p_temps.is_empty());
    }

    #[test]
    fn selects_m3_ultra_dual_die_temps() {
        let mut temps = Vec::new();
        for (core, base) in [40.0, 41.0, 42.0, 43.0].into_iter().enumerate() {
            temps.extend(make_triplet("Te0", core, base));
        }
        for (core, base) in [38.0, 39.0, 40.0, 41.0].into_iter().enumerate() {
            temps.extend(make_triplet("Te5", core, base));
        }
        for (i, base) in [50.0, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp1", i, base));
        }
        for (i, base) in [60.0, 61.0, 62.0, 63.0, 64.0, 65.0, 66.0, 67.0, 68.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp2", i, base));
        }
        for (i, base) in [48.0, 49.0, 50.0, 51.0, 52.0, 53.0, 54.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp6", i, base));
        }
        for (i, base) in [58.0, 59.0, 60.0, 61.0, 62.0, 63.0, 64.0, 65.0, 66.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp7", i, base));
        }

        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 8, 24);
        assert_eq!(
            vals(&e_temps),
            vec![40.0, 41.0, 42.0, 43.0, 38.0, 39.0, 40.0, 41.0]
        );
        assert_eq!(p_temps.len(), 24);
        assert_eq!(
            &vals(&p_temps)[..12],
            &[54.0, 55.0, 56.0, 60.0, 61.0, 62.0, 63.0, 64.0, 65.0, 66.0, 67.0, 68.0]
        );
        assert_eq!(
            &vals(&p_temps)[12..],
            &[52.0, 53.0, 54.0, 58.0, 59.0, 60.0, 61.0, 62.0, 63.0, 64.0, 65.0, 66.0]
        );
    }

    #[test]
    fn handles_partial_sensor_loss() {
        let mut temps = Vec::new();
        for (core, base) in [40.0, 41.0, 42.0, 43.0].into_iter().enumerate() {
            temps.extend(make_triplet("Te0", core, base));
        }
        for (core, base) in [38.0, 39.0, 40.0, 41.0].into_iter().enumerate() {
            temps.extend(make_triplet("Te5", core, base));
        }
        for (i, base) in [50.0, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp1", i, base));
        }
        for (i, base) in [60.0, 61.0, 62.0, 63.0, 64.0, 65.0, 66.0, 67.0, 68.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp2", i, base));
        }
        for (i, base) in [48.0, 49.0, 50.0, 51.0, 52.0, 53.0].into_iter().enumerate() {
            temps.extend(make_triplet("Tp6", i, base));
        }
        for (i, base) in [58.0, 59.0, 60.0, 61.0, 62.0, 63.0, 64.0, 65.0, 66.0]
            .into_iter()
            .enumerate()
        {
            temps.extend(make_triplet("Tp7", i, base));
        }

        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 8, 24);
        assert_eq!(e_temps.len(), 8);
        assert_eq!(p_temps.len(), 23);
    }

    #[test]
    fn selects_m5_max_primary_bank_no_te() {
        let mut temps = Vec::new();
        let tp0_suffixes = [
            '0', '4', '8', 'C', 'G', 'K', 'O', 'R', 'U', 'X', 'a', 'd', 'g', 'j', 'm', 'p', 'u',
            'y',
        ];
        for (i, &suffix) in tp0_suffixes.iter().enumerate() {
            temps.push(cpu_sensor(&format!("Tp0{suffix}"), 50.0 + i as f32));
        }
        for (i, &suffix) in ['E', 'I', 'Q', 'U', 'g'].iter().enumerate() {
            temps.push(cpu_sensor(&format!("Tp1{suffix}"), 40.0 + i as f32));
        }

        let (e_temps, p_temps) = selected_cpu_core_temps(&temps, 12, 6);
        assert_eq!(e_temps.len(), 12);
        assert_eq!(p_temps.len(), 6);
    }

    const ESCAPES: &str = "\x1b]52;c;AAAA\x07\x1b[2J";

    #[test]
    fn strip_control_chars_removes_c0_del_and_c1() {
        assert_eq!(strip_control_chars("a\x1bb"), "ab");
        assert_eq!(strip_control_chars("a\x07b"), "ab");
        assert_eq!(strip_control_chars("a\0b"), "ab");
        assert_eq!(strip_control_chars("a\nb\r\n"), "ab");
        assert_eq!(strip_control_chars("a\tb"), "ab");
        assert_eq!(strip_control_chars("a\x7fb"), "ab");
        assert_eq!(strip_control_chars("a\u{9b}2Jb"), "a2Jb");
        assert_eq!(strip_control_chars("a\u{80}\u{9d}\u{9f}b"), "ab");
        assert_eq!(strip_control_chars(ESCAPES), "]52;c;AAAA[2J");
        assert_eq!(strip_control_chars("\x1b\x07\0"), "");
    }

    #[test]
    fn strip_control_chars_keeps_printable_text() {
        for s in [
            "",
            "macpow (pid 1, 2.0 MB)",
            "Наушники",
            "日本語のキーボード",
            "AirPods Pro 🎧",
            "👩‍💻 ❤️",
            "café — naïve",
            "a\u{a0}b",
        ] {
            assert_eq!(strip_control_chars(s), s);
        }
    }

    #[test]
    fn hostile_names_reach_the_screen_without_control_characters() {
        let mut m = Metrics::default();
        m.top_processes.push(ProcessPower {
            pid: 4242,
            name: format!("evil{ESCAPES}"),
            power_w: 0.5,
            energy_mj: 1.0,
            alive: true,
            ..Default::default()
        });
        m.usb_devices.push(UsbDevice {
            name: format!("Stick{ESCAPES}"),
            ..Default::default()
        });
        m.bluetooth_devices.push(BluetoothDevice {
            name: format!("Buds{ESCAPES}"),
            minor_type: "Headphones".into(),
            connected: true,
            batteries: vec![(String::new(), "80%".into())],
        });

        let mut app = App::new(250);
        app.collapsed.clear();
        app.machine_name = "Test Mac".into();
        app.update(m);
        app.pinned = vec![app.session.proc_key_for(4242), usb_key(0)];

        let lines = render_screen(&mut app, 120, 60);
        let leaked: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains(char::is_control))
            .collect();
        assert!(
            leaked.is_empty(),
            "control characters reached the screen: {leaked:#?}"
        );

        for text in [
            " evil]52;c;AAAA[2J (pid 4242) — ≈500.0 mW [pinned]",
            " Stick]52;c;AAAA[2J (1.5Mbps) — ≤0.000 W [pinned]",
            "Buds]52;c;AAAA[2J Headphones [80%]",
        ] {
            assert!(
                lines.iter().any(|line| line.contains(text)),
                "missing {text:?} in {lines:#?}"
            );
        }
    }

    #[test]
    fn mem_column_displays_dram_and_live_process_memory_separately_from_labels() {
        let mut m = Metrics::default();
        m.dram_gb = 128;
        m.mem_used_gb = 82.3;
        m.soc.total_w = 5.0;
        m.soc.ecpu_clusters.push(CpuCluster {
            name: "ECPU".into(),
            total_w: 1.0,
            cores: vec![CpuCore {
                name: "ECPU0".into(),
                watts: 1.0,
            }],
        });
        m.top_processes.push(ProcessPower {
            pid: 101,
            name: "live-worker".into(),
            power_w: 0.4,
            energy_mj: 10.0,
            alive: true,
            phys_mem_bytes: 512 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 202,
            name: "exited-worker".into(),
            power_w: 0.0,
            energy_mj: 5.0,
            alive: false,
            phys_mem_bytes: 256 * 1024 * 1024,
            ..Default::default()
        });

        let mut app = App::new(250);
        app.update(m);
        let lines = render_screen(&mut app, 115, 40);

        // Hardware section shows DRAM used/total right on DRAM row:
        assert!(lines
            .iter()
            .any(|l| l.contains("Hardware") && l.contains("Power") && l.contains("Energy")));
        assert!(lines.iter().any(|l| l.contains("DRAM (82.3/128 GB)")));

        // Switch Software to `[Memory]` tab (key `2`):
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('2'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app.sw_mode, SoftwareMode::Memory);
        let lines = render_screen(&mut app, 115, 40);
        assert!(lines
            .iter()
            .any(|l| l.contains("Memory²") && l.contains("ΔRAM/s") && l.contains("Used RAM")));
        assert!(lines
            .iter()
            .any(|l| l.contains("All Processes") && l.contains("82.3/128 GB")));
        assert!(lines
            .iter()
            .any(|l| l.contains("live-worker (pid 101)") && l.contains("512.0 MB")));
        // Switch back to Power to verify dead process exists in Power tab without claiming live RAM in Memory tab:
        assert!(!lines.iter().any(|l| l.contains("256.0 MB")));
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('1'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let lines = render_screen(&mut app, 115, 40);
        assert!(lines
            .iter()
            .any(|l| l.contains("exited-worker (pid 202) [dead]")));
    }

    #[test]
    fn software_modes_cycle_power_disk_network_and_wakeups_with_inspector() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };

        let mut m = Metrics::default();
        m.dram_gb = 64;
        m.mem_used_gb = 24.0;
        m.all_procs_power_w = 1.5;
        m.all_procs_energy_mj = 3600.0 * 1000.0;
        m.all_procs_disk_bps = 20.0 * 1024.0 * 1024.0;
        m.all_procs_disk_bytes = 500 * 1024 * 1024;
        m.all_procs_net_bps = 4.0 * 1024.0 * 1024.0;
        m.all_procs_net_bytes = 128 * 1024 * 1024;
        m.all_procs_wakeups_per_sec = 240.0;
        m.all_procs_wakeups = 4800;
        m.power_assertions.push(PowerAssertion {
            name: "Video playback".into(),
            assertion_type: "PreventUserIdleDisplaySleep".into(),
            pid: 777,
        });
        m.top_processes.push(ProcessPower {
            pid: 777,
            name: "sync-daemon".into(),
            power_w: 1.5,
            pcpu_power_w: 0.9,
            ecpu_power_w: 0.2,
            gpu_power_w: 0.3,
            ssd_power_w: 0.1,
            energy_mj: 3600.0 * 1000.0,
            alive: true,
            phys_mem_bytes: 512 * 1024 * 1024,
            mem_delta_bps: 4.0 * 1024.0 * 1024.0,
            session_disk_read_bytes: 300 * 1024 * 1024,
            session_disk_write_bytes: 200 * 1024 * 1024,
            disk_read_bps: 12.0 * 1024.0 * 1024.0,
            disk_write_bps: 8.0 * 1024.0 * 1024.0,
            session_net_rx_bytes: 100 * 1024 * 1024,
            session_net_tx_bytes: 28 * 1024 * 1024,
            net_rx_bps: 3.0 * 1024.0 * 1024.0,
            net_tx_bps: 1.0 * 1024.0 * 1024.0,
            session_wakeups: 4800,
            wakeups_per_sec: 240.0,
            ..Default::default()
        });

        let mut app = App::new(250);
        app.update(m);

        // 1. Power mode + [no-sleep] assertion + multi-axis Inspector on bottom border
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("Software [ Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ ]")));
        // Move cursor onto the selectable `sw_tabs` row and switch modes with Right / Left arrows!
        let sw_tabs_idx = app
            .row_keys_cache
            .iter()
            .position(|k| *k == Some("sw_tabs"))
            .expect("sw_tabs row is selectable");
        app.cursor = sw_tabs_idx;
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Memory);
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Power);

        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("sync-daemon (pid 777) [no-sleep] — ≈1.500 W")));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Lock: DisplaySleep") && l.contains("Disk 20.0 MB/s")),
            "multi-axis Inspector should appear on chart bottom border"
        );

        // Expand process in [Power] mode: shows ONLY hardware power breakdown, NOT Disk Read / Net!
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("P-CPU") && l.contains("≈900.0 mW")));
        assert!(lines
            .iter()
            .any(|l| l.contains("GPU (Metal)") && l.contains("≈300.0 mW")));
        assert!(!lines.iter().any(|l| l.contains("↓ Download")));

        // 2. Tab -> Memory mode (`±ΔRAM/s` + `Used RAM` + Used RAM chart) + cursor steps onto Peak Footprint!
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Memory);
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines.iter().any(|l| l.contains("sync-daemon")
            && l.contains("+4.0 MB/s")
            && l.contains("512.0 MB")));
        let before_cur = app.cursor;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 130, 45);
        assert_eq!(
            app.cursor,
            before_cur + 1,
            "cursor must rest cleanly on Peak Footprint without snapping back"
        );
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 130, 45);

        // 3. Tab -> Disk I/O (expanded process shows ONLY Disk Read & Disk Write!)
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Disk);
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("Disk Read") && l.contains("12.0 MB/s")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Disk Write") && l.contains("8.0 MB/s")));
        assert!(!lines.iter().any(|l| l.contains("↓ Download")));
        assert!(!lines.iter().any(|l| l.contains("GPU (Metal)")));

        // 4. 'ь' -> Network (expanded process shows ONLY ↓ Download & ↑ Upload!)
        app.handle_key(KeyEvent::new(KeyCode::Char('ь'), KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Network);
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("↓ Download") && l.contains("3.0 MB/s")));
        assert!(!lines.iter().any(|l| l.contains("Disk Read")));

        // 5. Mouse click directly on `5:Wakeups` tab on the Software section header!
        let &(tab_y, tab_xs, _, _) = app
            .sw_tab_hits
            .iter()
            .find(|(_, _, _, mode)| *mode == SoftwareMode::Wakeups)
            .expect("Wakeups tab hit region recorded");
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tab_xs + 1,
            row: tab_y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.sw_mode, SoftwareMode::Wakeups);
        let lines = render_screen(&mut app, 130, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("Wakeups⁵") && l.contains("Wake/s")));
        assert!(lines
            .iter()
            .any(|l| l.contains("240.0/s") && l.contains("4.8k")));
    }

    #[test]
    fn app_grouping_folds_causal_children_while_keeping_unrelated_same_name_pids_separate() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
        // Causal parent-child app tree: Cursor (500) -> Cursor Helper (501, ppid=500, workspace="macpow")
        m.top_processes.push(ProcessPower {
            pid: 500,
            ppid: 1,
            name: "Cursor".into(),
            power_w: 0.6,
            energy_mj: 2000.0,
            alive: true,
            phys_mem_bytes: 512 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 501,
            ppid: 500,
            name: "Cursor Helper (Renderer)".into(),
            context: "macpow".into(),
            power_w: 0.9,
            energy_mj: 3000.0,
            alive: true,
            phys_mem_bytes: 1536 * 1024 * 1024,
            ..Default::default()
        });
        // Two unrelated `macpow` processes started in two separate zsh shells:
        m.top_processes.push(ProcessPower {
            pid: 801,
            ppid: 301,
            name: "macpow".into(),
            power_w: 0.08,
            energy_mj: 400.0,
            alive: true,
            phys_mem_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 802,
            ppid: 302,
            name: "macpow".into(),
            power_w: 0.07,
            energy_mj: 350.0,
            alive: true,
            phys_mem_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });

        let mut app = App::new(250);
        app.update(m);

        let lines = render_screen(&mut app, 125, 40);
        // Causal tree folds into one group rooted at pid 500 with workspace context tag:
        assert!(lines
            .iter()
            .any(|l| l.contains("Cursor · macpow (pid 500, 2 procs)") && l.contains("1.500 W")));
        assert!(!lines.iter().any(|l| l.contains("Cursor Helper (Renderer)")));
        // Unrelated `macpow` processes NEVER merge:
        assert!(lines.iter().any(|l| l.contains("macpow (pid 801)")));
        assert!(lines.iter().any(|l| l.contains("macpow (pid 802)")));
        assert!(!lines
            .iter()
            .any(|l| l.contains("macpow (pid 801, 2 procs)")));

        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert!(!app.grouped);
        let lines = render_screen(&mut app, 125, 40);
        assert!(lines.iter().any(|l| l.contains("Cursor (pid 500)")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Cursor Helper (Renderer) · macpow (pid 501)")));
    }

    #[test]
    fn live_search_pause_help_overlay_and_session_report_work_cleanly() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
        m.dram_gb = 64;
        m.mem_used_gb = 32.0;
        m.sys_power_w = 15.0;
        m.top_processes.push(ProcessPower {
            pid: 111,
            name: "postgres".into(),
            power_w: 0.2,
            energy_mj: 500.0,
            alive: true,
            phys_mem_bytes: 256 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 222,
            name: "nginx".into(),
            power_w: 0.1,
            energy_mj: 300.0,
            alive: true,
            phys_mem_bytes: 64 * 1024 * 1024,
            ..Default::default()
        });

        let mut app = App::new(250);
        app.machine_name = "M5 Max Test".into();
        app.update(m);

        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "post".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let lines = render_screen(&mut app, 120, 40);
        assert!(lines.iter().any(|l| l.contains("postgres (pid 111)")));
        assert!(!lines.iter().any(|l| l.contains("nginx (pid 222)")));
        assert!(
            !app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            "first Esc clears active search filter instead of quitting"
        );
        assert!(app.filter_query.is_empty());

        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(app.paused);
        let mut newer = Metrics::default();
        newer.sys_power_w = 99.0;
        app.ingest(newer);
        assert_eq!(app.metrics.sys_power_w, 15.0, "frozen while paused");
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(!app.paused);
        assert_eq!(app.metrics.sys_power_w, 99.0, "catches up on resume");

        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        assert!(app.show_help);
        let lines = render_screen(&mut app, 120, 40);
        // The selected row on the left; on the right how its numbers are
        // made, then the legend and the keys.
        for text in ["This row", "How these numbers are made"] {
            assert!(lines.iter().any(|l| l.contains(text)), "{text}: {lines:#?}");
        }
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let lines = render_screen(&mut app, 120, 40);
        for text in [
            "Keys: session and actions",
            "Keyboard layouts",
            "ANSI keyboard",
        ] {
            assert!(lines.iter().any(|l| l.contains(text)), "{text}: {lines:#?}");
        }
        assert!(!app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!app.show_help);

        let report = app.format_session_report();
        assert!(report.contains("# macpow Session Report — M5 Max Test"));
        assert!(report.contains("System Total:"));
    }

    #[test]
    fn smc_kirchhoff_rails_decompose_rest_of_system_without_double_counting() {
        let mut m = Metrics::default();
        m.sys_power_w = 32.5;
        m.soc.cpu_w = 5.0;
        m.soc.gpu_w = 4.2;
        m.soc.dram_w = 2.9;
        m.soc.fabric_w = 5.8;
        m.soc.total_w = 17.9;
        m.backlight_power_w = 5.2;
        m.wifi_power_w = 0.03;
        // Measured SMC board shunts:
        // VRM input = 9.3 + 7.5 + 2.4 + 5.5 = 24.7 W -> VRM loss = 24.7 - 17.9 = 6.80 W
        m.smc_rails = SmcRails {
            soc_vrm_w: 9.3,
            mvr_3v8_w: 7.5,
            pmic_behind_3v8: false,
            pmic_master_w: 2.4,
            pmic_slave_w: 5.5,
            vrm_input_w: 24.7,
            ssd_bank0_w: 0.40,
            ssd_bank1_w: 0.42,
            ssd_rail_w: 0.82,
            rail_5v_w: 0.75,
            keyboard_rail_w: Some(0.05),
            audio_rail_w: Some(0.08),
        };
        m.fans.push(FanInfo {
            id: 0,
            name: "Fan 0".into(),
            actual_rpm: 3000.0,
            min_rpm: 2300.0,
            max_rpm: 7800.0,
            estimated_power_w: 0.06,
            smc_power_w: Some(0.10),
        });
        m.temperatures.push(TempSensor {
            key: "TPSP".into(),
            category: "VRM".into(),
            value_celsius: 59.0,
            stale: false,
        });
        m.temperatures.push(TempSensor {
            key: "Ts0P".into(),
            category: "Trackpad".into(),
            value_celsius: 35.0,
            stale: false,
        });

        // Verify Kirchhoff sum:
        // SoC 17.9 + VRM 6.8 + SSD 0.82 + Disp 5.2 + Kbd 0.05 + Audio 0.08 + Fans 0.10
        // + 5V_IO (0.75 - 0.10 - 0.05 = 0.60) + WiFi 0.03 = 31.58 W -> Rest = 32.50 - 31.58 = 0.92 W
        let mut app = App::new(250);
        app.update(m);
        app.collapsed.remove("peripherals");
        app.collapsed.remove("human_io");
        let lines = render_screen(&mut app, 130, 45);

        assert!(lines.iter().any(|l| l.contains("VRM / PMIC (72% eff)")
            && l.contains("6.800 W")
            && l.contains("59°C")));
        // SSD, Fans, Keyboard, Audio are measured via SMC (no `≈` prefix!):
        assert!(lines
            .iter()
            .any(|l| l.contains("SSD") && l.contains("0.820 W") && !l.contains("≈0.820 W")));
        assert!(lines
            .iter()
            .any(|l| l.contains("5V System Rail (IO)") && l.contains("0.600 W")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Trackpad / Palmrest") && l.contains("35°C")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Rest of System") && l.contains("≈0.920 W")));

        // Expanding VRM shows live thermal-colored stage losses summing to 6.800 W:
        app.collapsed.remove("vrm");
        let lines = render_screen(&mut app, 130, 45);
        // 9.3 / 24.7 * 6.8 = 2.560 W
        assert!(lines
            .iter()
            .any(|l| l.contains("SoC Buck VRM (PSVR · 9.3W in)") && l.contains("≈2.560 W")));
    }

    #[test]
    fn energy_wh_and_mwh_right_edges_align_without_overflowing_into_sparkline() {
        for &wh in &[
            0.0, 0.06952, 0.2571, 0.77549, 0.99999, 1.468, 38.646, 999.999,
        ] {
            let exact = fmt_wh(wh);
            let approx = format!("≈{}", exact.trim_start());
            assert!(
                exact.width() <= COL_TOT as usize,
                "fmt_wh({wh}) = {exact:?} ({} cols) exceeds COL_TOT={COL_TOT}",
                exact.width()
            );
            assert!(
                approx.width() <= COL_TOT as usize,
                "approx({wh}) = {approx:?} ({} cols) exceeds COL_TOT={COL_TOT}",
                approx.width()
            );
        }
        assert_eq!(fmt_wh(38.646).width(), fmt_wh(0.2571).width());

        let mut m = Metrics::default();
        m.sys_power_w = 30.0;
        m.soc.total_w = 15.0;
        m.soc.cpu_w = 15.0;
        m.cumulative.sys_wh = 38.646;
        m.cumulative.cpu_wh = 21.235;
        m.cumulative.ssd_wh = 0.2571;
        m.ssd_power_w = 0.106;
        let mut app = App::new(250);
        app.update(m);
        let lines = render_screen(&mut app, 120, 35);
        let sys_line = lines.iter().find(|l| l.contains("38.646 Wh")).unwrap();
        let ssd_line = lines.iter().find(|l| l.contains("257.10 mWh")).unwrap();
        let wh_end = sys_line.find("Wh").unwrap() + "Wh".len();
        let mwh_end = ssd_line.find("mWh").unwrap() + "mWh".len();
        // Compare display column positions (char width, not UTF-8 byte offsets due to `≈` / tree glyphs):
        let wh_col = sys_line[..wh_end].width();
        let mwh_col = ssd_line[..mwh_end].width();
        assert_eq!(
            wh_col, mwh_col,
            "Wh and mWh must end on the exact same display column!\n  sys: {sys_line}\n  ssd: {ssd_line}"
        );
        let pct_pos = sys_line
            .find("100%")
            .expect("100% column present on System Total");
        assert!(
            pct_pos > wh_end,
            "% column must appear immediately AFTER Total column: {sys_line}"
        );
    }

    #[test]
    fn procargs_context_extracts_cursor_workspaces_chrome_services_and_cli_scripts() {
        use crate::process_power::parse_procargs_context;
        assert_eq!(
            parse_procargs_context(
                "Cursor Helper (Plugin)",
                &["Cursor Helper (Plugin): extension-host (user) macpow [4-5]".into()]
            ),
            "macpow"
        );
        assert_eq!(
            parse_procargs_context(
                "Google Chrome Helper",
                &[
                    "Google Chrome Helper".into(),
                    "--type=utility".into(),
                    "--utility-sub-type=network.mojom.NetworkService".into(),
                ]
            ),
            "Network"
        );
        assert_eq!(
            parse_procargs_context(
                "rustc",
                &[
                    "rustc".into(),
                    "--crate-name".into(),
                    "macpow".into(),
                    "--edition=2021".into(),
                ]
            ),
            "macpow"
        );
        assert_eq!(
            parse_procargs_context(
                "node",
                &[
                    "node".into(),
                    "/Users/dev/Projects/webapp/node_modules/.bin/next".into(),
                ]
            ),
            "webapp · next"
        );
    }

    #[test]
    fn freq_and_compact_temp_range_have_clean_gap_without_sticking() {
        let mut m = Metrics::default();
        m.sys_power_w = 20.0;
        m.soc.total_w = 10.0;
        m.soc.gpu_w = 4.0;
        m.soc.gpu_freq_mhz = 2258;
        m.temperatures.push(TempSensor {
            key: "Tg01".into(),
            category: "GPU".into(),
            value_celsius: 53.0,
            stale: false,
        });
        m.temperatures.push(TempSensor {
            key: "Tg02".into(),
            category: "GPU".into(),
            value_celsius: 69.0,
            stale: false,
        });
        let mut app = App::new(250);
        app.update(m);
        let lines = render_screen(&mut app, 120, 35);
        let gpu_line = lines.iter().find(|l| l.contains("2258 MHz")).unwrap();
        assert!(
            gpu_line.contains("53–69°C"),
            "group temp should render compact range without parens: {gpu_line}"
        );
        assert!(
            !gpu_line.contains("MHz53"),
            "Freq and Temp must never touch without whitespace: {gpu_line}"
        );
        assert!(
            gpu_line.contains("2258 MHz   53–69°C"),
            "expected clean 3-space separation between 2258 MHz and 53–69°C: {gpu_line}"
        );
        assert_eq!(fmt_pct(0.0), "");
        assert_eq!(fmt_pct(0.2), "  0%");
        assert_eq!(fmt_pct(4.2), "  4%");
        assert_eq!(fmt_pct(55.4), " 55%");
        assert_eq!(fmt_pct(99.8), "100%");
    }

    #[test]
    fn filter_mode_supports_left_right_expand_collapse_and_highlights_match() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::style::Color;
        let mut m = Metrics::default();
        m.sys_power_w = 10.0;
        let pool_id = crate::process_power::system_pool_group_id("LegacyImporterHost");
        for pid in [1704, 1705] {
            m.top_processes.push(ProcessPower {
                pid,
                ppid: 1,
                group_root_pid: pool_id,
                group_root_name: "LegacyImporterHost".into(),
                name: "LegacyImporterHost".into(),
                power_w: 0.1,
                energy_mj: 200.0,
                alive: true,
                phys_mem_bytes: 18 * 1024 * 1024,
                ..Default::default()
            });
        }
        let mut app = App::new(250);
        app.update(m);
        let _ = render_screen(&mut app, 120, 40);

        // Enter live filter and type "porter" WITHOUT pressing Enter.
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "porter".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.filter_editing, "still in live filter editing mode");

        // Verify collapsed group is selected and "porter" is highlighted in golden-amber!
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buf = terminal.backend().buffer();
        let mut hl_chars = String::new();
        for y in 0..40 {
            for x in 0..120 {
                let cell = &buf[(x, y)];
                if cell.bg == Color::Rgb(255, 210, 60) {
                    hl_chars.push_str(cell.symbol());
                }
            }
        }
        assert_eq!(
            hl_chars, "porter",
            "matched substring should be highlighted"
        );

        // Press Right arrow WHILE filter_editing is true -> expands the group!
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let expanded = render_screen(&mut app, 120, 40);
        assert!(
            expanded
                .iter()
                .any(|l| l.contains("LegacyImporterHost (pid 1704)")),
            "Right arrow in filter mode must expand tree node"
        );

        // Press Left arrow WHILE filter_editing is true -> collapses the group back!
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        let recollapsed = render_screen(&mut app, 120, 40);
        assert!(
            !recollapsed
                .iter()
                .any(|l| l.contains("LegacyImporterHost (pid 1704)")),
            "Left arrow in filter mode must collapse tree node"
        );
    }

    #[test]
    fn multi_window_app_builds_generalized_scope_role_and_ppid_hierarchy() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut m = Metrics::default();
        m.sys_power_w = 12.0;
        let mk = |pid: i32, ppid: i32, name: &str, ctx: &str, mb: u64| ProcessPower {
            pid,
            ppid,
            group_root_pid: 100,
            group_root_name: "StudioApp".into(),
            name: name.into(),
            context: ctx.into(),
            power_w: 0.1,
            energy_mj: mb as f64 * 10.0,
            alive: true,
            phys_mem_bytes: mb * 1024 * 1024,
            ..Default::default()
        };
        m.top_processes.extend([
            mk(100, 1, "StudioApp", "", 200),
            mk(101, 100, "StudioApp Renderer", "", 900),
            mk(102, 100, "StudioApp Renderer", "", 800),
            mk(103, 100, "StudioApp Renderer", "", 700),
            mk(110, 100, "StudioApp Plugin", "alpha", 300),
            mk(111, 110, "lsp-worker", "semantic", 600),
            mk(112, 100, "StudioApp Helper", "alpha · fileWatcher", 100),
        ]);

        let mut app = App::new(250);
        app.sw_mode = SoftwareMode::Memory;
        app.proc_slice = ProcessSlice::Cumulative;
        app.update(m);
        let _ = render_screen(&mut app, 120, 45);

        // Select StudioApp via filter, then clear filter so we inspect normal unfiltered tree labels!
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "StudioApp".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let lvl1 = render_screen(&mut app, 120, 45);
        assert!(
            lvl1.iter()
                .any(|l| l.contains("StudioApp Renderer (3 procs)")),
            "3 leaf renderers must bucket into one role folder: {lvl1:#?}"
        );
        assert!(
            lvl1.iter().any(|l| l.contains("alpha (3 procs)")),
            "siblings sharing window/workspace scope 'alpha' must group into a scope folder: {lvl1:#?}"
        );
        assert!(
            lvl1.iter()
                .any(|l| l.contains("StudioApp · main (pid 100)")),
            "root process itself appears as · main: {lvl1:#?}"
        );
        assert!(
            !lvl1.iter().any(|l| l.contains("lsp-worker")),
            "nested grandchild stays collapsed until drilled into"
        );

        // Drill down with arrow keys: Down -> StudioApp Renderer, Down -> alpha (3 procs), Right -> expand alpha!
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let lvl2 = render_screen(&mut app, 120, 45);
        assert!(
            lvl2.iter()
                .any(|l| l.contains("StudioApp Plugin (pid 110, 2 procs)")),
            "expanding scope folder reveals collapsible ppid subtree: {lvl2:#?}"
        );
        assert!(
            lvl2.iter()
                .any(|l| l.contains("StudioApp Helper · fileWatcher (pid 112)")),
            "redundant 'alpha · ' scope prefix is stripped inside 'alpha' folder: {lvl2:#?}"
        );

        // Right moves into StudioApp Plugin (pid 110, 2 procs), next Right expands it to reveal self + lsp-worker!
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let lvl3 = render_screen(&mut app, 120, 45);
        assert!(
            lvl3.iter()
                .any(|l| l.contains("StudioApp Plugin · self (pid 110)")),
            "expanding parent helper shows its own footprint as · self: {lvl3:#?}"
        );
        assert!(
            lvl3.iter()
                .any(|l| l.contains("lsp-worker · semantic (pid 111)")),
            "grandchild lsp-worker appears inside parent helper subtree: {lvl3:#?}"
        );
    }

    #[test]
    fn click_never_jumps_scroll_display_precedes_storage_and_window_badge_resolves() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let mut m = Metrics::default();
        m.sys_power_w = 14.0;
        // Windowed app vs headless background daemon + 25 extra processes so total_rows > vis_h
        m.top_processes.push(ProcessPower {
            pid: 500,
            ppid: 1,
            group_root_pid: 500,
            group_root_name: "Safari".into(),
            name: "Safari".into(),
            window_count: 2,
            power_w: 1.5,
            energy_mj: 5000.0,
            alive: true,
            phys_mem_bytes: 512 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 501,
            ppid: 500,
            group_root_pid: 500,
            group_root_name: "Safari".into(),
            name: "WebContent".into(),
            window_count: 0,
            power_w: 0.5,
            energy_mj: 1000.0,
            alive: true,
            phys_mem_bytes: 256 * 1024 * 1024,
            ..Default::default()
        });
        for i in 0..25 {
            m.top_processes.push(ProcessPower {
                pid: 2000 + i,
                ppid: 1,
                name: format!("worker_{i:02}"),
                power_w: 0.05,
                energy_mj: (100 - i) as f64 * 10.0,
                alive: true,
                phys_mem_bytes: 16 * 1024 * 1024,
                ..Default::default()
            });
        }

        let mut app = App::new(250);
        app.update(m);
        let screen0 = render_screen(&mut app, 120, 26);

        // 1. Display must precede Storage (SSD) in Hardware
        let disp_pos = screen0
            .iter()
            .position(|l| l.contains("Display"))
            .expect("Display row present");
        let ssd_pos = screen0
            .iter()
            .position(|l| l.contains("Storage (SSD)"))
            .expect("Storage row present");
        assert!(
            disp_pos < ssd_pos,
            "Display ({disp_pos}) must appear above Storage ({ssd_pos})"
        );

        // 2. Clicking near the bottom of the visible viewport must NOT jump `tree_scroll`!
        assert_eq!(app.tree_scroll, 0);
        let click_row_y = app.tree_data_y + (app.tree_vis_h as u16) - 3;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 20,
            row: click_row_y,
            modifiers: KeyModifiers::NONE,
        });
        let _ = render_screen(&mut app, 120, 26);
        assert_eq!(
            app.tree_scroll, 0,
            "clicking a visible row must never auto-scroll / jump viewport"
        );

        // 3. Window badge `❐ ` appears on windowed Safari group, not on headless worker_00,
        //    and `selected_window_pid()` resolves to 500 even from child WebContent!
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "Safari".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let safari_screen = render_screen(&mut app, 120, 30);
        assert!(
            safari_screen.iter().any(|l| l.contains("Safari ❐")),
            "windowed app must display ❐ indicator right after name: {safari_screen:#?}"
        );
        assert_eq!(app.selected_window_pid(), Some(500));

        // Expand Safari and move onto headless WebContent child -> `w` still resolves parent Safari window (500)!
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 120, 30);
        assert_eq!(
            app.selected_window_pid(),
            Some(500),
            "pressing w on child helper inside windowed app should resolve parent app window"
        );
    }

    #[test]
    fn switching_tabs_keeps_selected_app_even_across_group_and_single_pid_shapes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut m = Metrics::default();
        m.sys_power_w = 10.0;
        // Slack has 2 processes in Memory (`grp.row.712`), but ONLY 1 helper has Network bytes (`proc.713`)!
        m.top_processes.push(ProcessPower {
            pid: 712,
            ppid: 1,
            group_root_pid: 712,
            group_root_name: "Slack".into(),
            name: "Slack".into(),
            window_count: 1,
            power_w: 0.2,
            energy_mj: 500.0,
            alive: true,
            phys_mem_bytes: 300 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 713,
            ppid: 712,
            group_root_pid: 712,
            group_root_name: "Slack".into(),
            name: "Slack Helper".into(),
            context: "Network".into(),
            power_w: 0.1,
            energy_mj: 200.0,
            net_rx_bps: 4096.0,
            session_net_rx_bytes: 1_000_000,
            alive: true,
            phys_mem_bytes: 120 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 888,
            ppid: 1,
            group_root_pid: 888,
            group_root_name: "Calendar".into(),
            name: "Calendar".into(),
            window_count: 1,
            alive: true,
            phys_mem_bytes: 90 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 889,
            ppid: 1,
            group_root_pid: 889,
            group_root_name: "Notes".into(),
            name: "Notes".into(),
            alive: true,
            phys_mem_bytes: 80 * 1024 * 1024,
            ..Default::default()
        });
        for i in 0..10 {
            m.top_processes.push(ProcessPower {
                pid: 3000 + i,
                ppid: 1,
                name: format!("other_{i}"),
                power_w: 0.5,
                energy_mj: 2000.0,
                disk_read_bps: 2048.0,
                session_disk_read_bytes: 500_000,
                net_rx_bps: 8192.0,
                session_net_rx_bytes: 5_000_000,
                wakeups_per_sec: 12.0,
                session_wakeups: 300,
                alive: true,
                phys_mem_bytes: 500 * 1024 * 1024,
                ..Default::default()
            });
        }

        let mut app = App::new(250);
        app.sw_mode = SoftwareMode::Memory;
        app.update(m);
        let _ = render_screen(&mut app, 120, 45);

        // Select Slack on Memory tab (`grp.row`), then clear filter
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "Slack".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.row_root_pids_cache[app.cursor], Some(712));

        // Cycle through ALL 5 tabs (`m` × 5: Disk -> Network -> Wakeups -> Power -> Memory):
        // Slack has 0 Disk and 0 Wakeups, yet MUST appear with zeros while selected
        // (whereas unselected zero-I/O `Calendar` and `Notes` remain filtered out!).
        for expected_mode in [
            SoftwareMode::Disk,
            SoftwareMode::Network,
            SoftwareMode::Wakeups,
            SoftwareMode::Power,
            SoftwareMode::Memory,
        ] {
            app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
            assert_eq!(app.sw_mode, expected_mode);
            let lines = render_screen(&mut app, 120, 45);
            assert_eq!(
                app.row_root_pids_cache[app.cursor],
                Some(712),
                "Slack must stay selected on {expected_mode:?}"
            );
            if matches!(expected_mode, SoftwareMode::Disk | SoftwareMode::Wakeups) {
                assert!(
                    lines.iter().any(|l| l.contains("Slack")),
                    "selected zero-activity Slack must be shown with zeros on {expected_mode:?}"
                );
                assert!(
                    !lines.iter().any(|l| l.contains("Calendar"))
                        && !lines.iter().any(|l| l.contains("Notes")),
                    "unselected zero-activity apps must NOT clutter {expected_mode:?}"
                );
            }
        }

        // Now select zero-I/O `Calendar (pid 888)` on Memory, switch to Disk (`3`),
        // verify it renders with `0 B/s` & `0 B`, then move cursor up onto `other_9`
        // and confirm `Calendar` disappears immediately once no longer selected!
        let cal_idx = app
            .row_pids_cache
            .iter()
            .position(|&p| p == Some(888))
            .expect("Calendar present on Memory tab");
        app.cursor = cal_idx;
        app.sync_cursor_key();

        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Disk);
        let disk_with_cal = render_screen(&mut app, 120, 45);
        assert_eq!(app.row_pids_cache[app.cursor], Some(888));
        assert!(
            disk_with_cal
                .iter()
                .any(|l| l.contains("Calendar") && l.contains("0 B/s") && l.contains("0 B")),
            "Calendar must render with 0 B/s and 0 B on Disk tab:\n{disk_with_cal:#?}"
        );
        assert!(!disk_with_cal.iter().any(|l| l.contains("Notes")));

        // Move cursor up (`k`) off `Calendar` onto `other_9`: `Calendar` vanishes cleanly!
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        let disk_after_move = render_screen(&mut app, 120, 45);
        assert_eq!(app.row_pids_cache[app.cursor], Some(3009));
        assert!(
            !disk_after_move.iter().any(|l| l.contains("Calendar")),
            "zero-disk Calendar must disappear once deselected"
        );
    }

    #[test]
    fn adapter_usb_pd_modes_and_mouse_chart_resize_work_cleanly() {
        use crate::types::AdapterPdo;
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut m = Metrics::default();
        m.sys_power_w = 32.0;
        m.adapter_power_w = 56.0;
        m.adapter.connected = true;
        m.adapter.watts = 65;
        m.adapter.voltage_mv = 20_000;
        m.adapter.current_ma = 3_250;
        m.adapter.active_pdo_index = Some(4);
        m.adapter.pdos = vec![
            AdapterPdo {
                index: 0,
                voltage_mv: 5_000,
                current_ma: 3_000,
            },
            AdapterPdo {
                index: 1,
                voltage_mv: 9_000,
                current_ma: 3_000,
            },
            AdapterPdo {
                index: 2,
                voltage_mv: 12_000,
                current_ma: 3_000,
            },
            AdapterPdo {
                index: 3,
                voltage_mv: 15_000,
                current_ma: 3_000,
            },
            AdapterPdo {
                index: 4,
                voltage_mv: 20_000,
                current_ma: 3_250,
            },
        ];
        m.cumulative.adapter_smc_wh = 0.0;

        let mut app = App::new(250);
        app.collapsed.remove("adapter");
        app.update(m.clone());
        m.cumulative.adapter_smc_wh = 0.250; // 250 mWh charged in 20V mode
        app.update(m);

        let lines = render_screen(&mut app, 120, 40);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Power Adapter 65W (20.0V × 3.25A · 5 PD modes)")),
            "adapter header should summarize negotiated mode and PD count: {lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("USB-PD  5.0V × 3.00A (15W max)")),
            "5V PDO listed inside Power Adapter: {lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("USB-PD 20.0V × 3.25A (65W max) [active]")
                    && l.contains("250.00 mWh")
                    && l.contains("100%")),
            "active 20V PDO shows accumulated Wh and 100% share: {lines:#?}"
        );

        // Mouse-drag top border of bottom chart upward to double its height (7 -> 14)!
        assert_eq!(app.chart_slot_height, 7);
        let cy = app.chart_top_y.expect("chart visible");
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 40,
            row: cy,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.dragging_chart_border);
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 40,
            row: 25, // 40 - 1 - 25 = 14 rows tall!
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 40,
            row: 25,
            modifiers: KeyModifiers::NONE,
        });
        assert!(!app.dragging_chart_border);
        assert_eq!(app.chart_slot_height, 14);
    }

    #[test]
    fn sticky_section_headers_displace_each_other_without_stacking() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };

        let mut m = Metrics::default();
        m.sys_power_w = 18.0;
        m.adapter.connected = true;
        m.adapter.watts = 65;
        m.adapter.voltage_mv = 20_000;
        m.adapter.current_ma = 3_250;
        for i in 0..30 {
            m.top_processes.push(ProcessPower {
                pid: 4000 + i,
                ppid: 1,
                name: format!("app_{i:02}"),
                power_w: 0.1,
                energy_mj: (50 - i) as f64 * 10.0,
                alive: true,
                phys_mem_bytes: 32 * 1024 * 1024,
                ..Default::default()
            });
        }

        let mut app = App::new(250);
        app.collapsed.clear(); // Expand Hardware so Hardware spans several rows too
        app.update(m);

        // 1. At top (`scroll == 0`), top row `lines[1]` is `Power Supply`
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        let top_screen = render_screen(&mut app, 130, 22);
        assert!(
            top_screen[1].contains("Power Supply"),
            "top row starts with Power Supply: {}",
            top_screen[1]
        );

        // 2. Scroll down into middle of Hardware -> `Hardware` displaces `Power Supply` on `lines[1]`!
        for _ in 0..10 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        let hw_screen = render_screen(&mut app, 130, 22);
        assert!(
            hw_screen[1].contains("Hardware"),
            "Hardware header sticks at lines[1], displacing Power Supply: {}",
            hw_screen[1]
        );
        assert!(
            !hw_screen[1].contains("Power Supply") && !hw_screen[2].contains("Power Supply"),
            "Power Supply does not stack beneath or above Hardware"
        );

        // 3. Scroll down deep into Software (`End`) -> `Software [ Power (1) | ... ]` displaces `Hardware` on `lines[1]`!
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let sw_screen = render_screen(&mut app, 130, 22);
        assert!(
            sw_screen[1].contains("Software [ Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ ]"),
            "Software header with superscript numbered tabs sticks at lines[1]: {}",
            sw_screen[1]
        );
        assert!(
            !sw_screen[2].contains("Hardware") && !sw_screen[2].contains("Power Supply"),
            "earlier headers never stack under sticky Software header: {}",
            sw_screen[2]
        );

        // 4. Clicking `Memory (2)` right on the sticky `Software` header at row `y = 1` switches tabs!
        let (tab_y, tab_xs, _, _) = app
            .sw_tab_hits
            .iter()
            .copied()
            .find(|(_, _, _, mode)| *mode == SoftwareMode::Memory)
            .expect("Memory (2) tab hit box registered on sticky header");
        assert_eq!(tab_y, 1);
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tab_xs + 2,
            row: tab_y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.sw_mode, SoftwareMode::Memory);
    }

    #[test]
    fn network_mode_renders_remote_endpoints_sorts_slices_resets_and_navigates_every_row() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
        m.sys_power_w = 12.0;
        m.all_procs_net_bps = 113.0 * 1024.0;
        m.all_procs_net_bytes = 100 * 1024 * 1024;

        // Grouped multi-process app (`Cursor`: pid 500 + helper pid 501)
        m.top_processes.push(ProcessPower {
            pid: 500,
            ppid: 1,
            group_root_pid: 500,
            group_root_name: "Cursor".into(),
            name: "Cursor".into(),
            window_count: 1,
            alive: true,
            net_rx_bps: 20.0 * 1024.0,
            net_tx_bps: 10.0 * 1024.0,
            session_net_rx_bytes: 50 * 1024 * 1024,
            session_net_tx_bytes: 10 * 1024 * 1024,
            net_endpoints: vec![NetEndpoint {
                host: "amazonaws.com".into(),
                rx_bps: 20.0 * 1024.0,
                tx_bps: 10.0 * 1024.0,
                session_rx_bytes: 50 * 1024 * 1024,
                session_tx_bytes: 10 * 1024 * 1024,
            }],
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 501,
            ppid: 500,
            group_root_pid: 500,
            group_root_name: "Cursor".into(),
            name: "Cursor Helper".into(),
            context: "Network".into(),
            alive: true,
            net_rx_bps: 60.0 * 1024.0,
            net_tx_bps: 10.0 * 1024.0,
            session_net_rx_bytes: 15 * 1024 * 1024,
            session_net_tx_bytes: 5 * 1024 * 1024,
            net_endpoints: vec![
                NetEndpoint {
                    host: "cloudflare.com".into(),
                    rx_bps: 55.0 * 1024.0,
                    tx_bps: 5.0 * 1024.0,
                    session_rx_bytes: 8 * 1024 * 1024,
                    session_tx_bytes: 2 * 1024 * 1024,
                },
                NetEndpoint {
                    host: "github.com".into(),
                    rx_bps: 5.0 * 1024.0,
                    tx_bps: 5.0 * 1024.0,
                    session_rx_bytes: 7 * 1024 * 1024,
                    session_tx_bytes: 3 * 1024 * 1024,
                },
            ],
            ..Default::default()
        });
        // Standalone daemon (`apsd`: 15 MB on `apple.com:5223` + 5 MB unattributed remainder -> `Other Hosts`!)
        m.top_processes.push(ProcessPower {
            pid: 379,
            ppid: 1,
            name: "apsd".into(),
            alive: true,
            net_rx_bps: 10.0 * 1024.0,
            net_tx_bps: 3.0 * 1024.0,
            session_net_rx_bytes: 16 * 1024 * 1024,
            session_net_tx_bytes: 4 * 1024 * 1024,
            net_endpoints: vec![NetEndpoint {
                host: "apple.com:5223".into(),
                rx_bps: 8.0 * 1024.0,
                tx_bps: 2.0 * 1024.0,
                session_rx_bytes: 12 * 1024 * 1024,
                session_tx_bytes: 3 * 1024 * 1024,
            }],
            ..Default::default()
        });

        let mut app = App::new(250);
        app.update(m);

        // Switch to Network (`4`) and interactively expand `apsd (pid 379)`:
        // Its `⇄ apple.com:5223` and `⇄ Other Hosts` rows must start collapsed (`▸ ⇄ ...`),
        // with named `apple.com:5223` above `Other Hosts`!
        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Network);
        let _ = render_screen(&mut app, 130, 55);

        let apsd_idx = app
            .row_labels_cache
            .iter()
            .position(|l| l.contains("apsd (pid 379)"))
            .expect("apsd row visible");
        app.cursor = apsd_idx;
        app.sync_cursor_key();
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let apsd_expanded = render_screen(&mut app, 130, 55);
        let apple_collapsed_pos = apsd_expanded
            .iter()
            .position(|l| l.contains("▸ ⇄ apple.com:5223"))
            .expect("apple.com:5223 must start collapsed");
        let other_collapsed_pos = apsd_expanded
            .iter()
            .position(|l| l.contains("▸ ⇄ Other Hosts") && l.contains("5.0 MB"))
            .expect("unattributed 5.0 MB remainder must appear as collapsed ⇄ Other Hosts");
        assert!(
            apple_collapsed_pos < other_collapsed_pos,
            "named host must appear above Other Hosts"
        );

        // Move onto `⇄ apple.com:5223` and press `Right` (`→`) to expand its Download & Upload!
        let apple_idx = app
            .row_labels_cache
            .iter()
            .position(|l| l == "⇄ apple.com:5223")
            .expect("apple.com:5223 host row present");
        app.cursor = apple_idx;
        app.sync_cursor_key();
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let host_expanded = render_screen(&mut app, 130, 60);
        assert!(
            host_expanded
                .iter()
                .any(|l| l.contains("▾ ⇄ apple.com:5223")
                    && l.contains("15%")
                    && l.contains("10.0 KB/s")
                    && l.contains("15.0 MB")),
            "expanded apple.com:5223 header missing:\n{host_expanded:#?}"
        );
        // Verify child `├─ ↓ Download` (8.0 KB/s, 12.0 MB, 12%) and `└─ ↑ Upload` (2.0 KB/s, 3.0 MB, 3%)
        // appear immediately beneath `▾ ⇄ apple.com:5223`!
        let apple_line_pos = host_expanded
            .iter()
            .position(|l| l.contains("▾ ⇄ apple.com:5223"))
            .unwrap();
        let dl_line = &host_expanded[apple_line_pos + 1];
        let ul_line = &host_expanded[apple_line_pos + 2];
        assert!(
            dl_line.contains("├─ ↓ Download")
                && dl_line.contains("12%")
                && dl_line.contains("8.0 KB/s")
                && dl_line.contains("12.0 MB"),
            "unexpected host ↓ Download row: {dl_line:?}"
        );
        assert!(
            ul_line.contains("└─ ↑ Upload")
                && ul_line.contains("3%")
                && ul_line.contains("2.0 KB/s")
                && ul_line.contains("3.0 MB"),
            "unexpected host ↑ Upload row: {ul_line:?}"
        );

        // Navigate Down onto `↓ Download`, Down onto `↑ Upload`, Left back to `⇄ apple.com:5223`,
        // and Left again to collapse `⇄ apple.com:5223`!
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 130, 60);
        assert_eq!(app.cursor, apple_idx + 1);
        assert_eq!(app.row_labels_cache[app.cursor], "↓ Download");

        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 130, 60);
        assert_eq!(app.cursor, apple_idx + 2);
        assert_eq!(app.row_labels_cache[app.cursor], "↑ Upload");

        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 130, 60);
        assert_eq!(
            app.cursor, apple_idx,
            "Left on Upload child must jump back to parent host row"
        );
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        let host_recollapsed = render_screen(&mut app, 130, 60);
        assert!(
            host_recollapsed
                .iter()
                .any(|l| l.contains("▸ ⇄ apple.com:5223")),
            "second Left on expanded host row must collapse it"
        );

        // Now expand all (`+`) so AppGroup, SubNodes, PIDs, AND every `⇄ <host>` (including `Other Hosts`) expand!
        app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
        let lines = render_screen(&mut app, 130, 80);

        // Domain rows must NEVER display the desktop window badge `❐` (only app/process rows do),
        // while `selected_window_pid()` still walks parent links to `Cursor` (pid 500)!
        for line in lines.iter().filter(|l| l.contains("⇄ ")) {
            assert!(
                !line.contains('❐'),
                "domain row must not render window badge ❐: {line:?}"
            );
        }
        let aws_row_idx = app
            .row_labels_cache
            .iter()
            .position(|l| l == "⇄ amazonaws.com")
            .unwrap();
        app.cursor = aws_row_idx + 1; // `↓ Download` under `⇄ amazonaws.com`
        app.sync_cursor_key();
        assert_eq!(
            app.selected_window_pid(),
            Some(500),
            "pressing w on host Download child still resolves parent Cursor window"
        );

        // Verify `▾ ⇄ Other Hosts` expands into `↓ Download` (2.0 KB/s, 4.0 MB) and `↑ Upload` (1.0 KB/s, 1.0 MB):
        let other_pos = lines
            .iter()
            .position(|l| {
                l.contains("▾ ⇄ Other Hosts") && l.contains("3.0 KB/s") && l.contains("5.0 MB")
            })
            .expect("missing expanded Other Hosts row");
        assert!(
            lines[other_pos + 1].contains("├─ ↓ Download")
                && lines[other_pos + 1].contains("2.0 KB/s")
                && lines[other_pos + 1].contains("4.0 MB")
        );
        assert!(
            lines[other_pos + 2].contains("└─ ↑ Upload")
                && lines[other_pos + 2].contains("1.0 KB/s")
                && lines[other_pos + 2].contains("1.0 MB")
        );

        // Verify remote hosts render with `%` share, live rate, session bytes, AND expanded Rx/Tx:
        let aws_pos = lines
            .iter()
            .position(|l| {
                l.contains("▾ ⇄ amazonaws.com")
                    && l.contains("60%")
                    && l.contains("30.0 KB/s")
                    && l.contains("60.0 MB")
            })
            .expect("missing expanded amazonaws.com row");
        assert!(
            lines[aws_pos + 1].contains("├─ ↓ Download")
                && lines[aws_pos + 1].contains("50%")
                && lines[aws_pos + 1].contains("20.0 KB/s")
                && lines[aws_pos + 1].contains("50.0 MB")
        );
        assert!(
            lines[aws_pos + 2].contains("└─ ↑ Upload")
                && lines[aws_pos + 2].contains("10%")
                && lines[aws_pos + 2].contains("10.0 KB/s")
                && lines[aws_pos + 2].contains("10.0 MB")
        );
        assert!(lines.iter().any(|l| l.contains("▾ ⇄ cloudflare.com")
            && l.contains("60.0 KB/s")
            && l.contains("10.0 MB")));
        assert!(lines.iter().any(|l| l.contains("▾ ⇄ github.com")
            && l.contains("10.0 KB/s")
            && l.contains("10.0 MB")));

        // Verify slice sorting (`s`):
        // Default `Cumulative` (`sort:total`): amazonaws.com (60 MB) precedes cloudflare.com (10 MB)
        let pos_aws_tot = lines
            .iter()
            .position(|l| l.contains("⇄ amazonaws.com"))
            .unwrap();
        let pos_cf_tot = lines
            .iter()
            .position(|l| l.contains("⇄ cloudflare.com"))
            .unwrap();
        assert!(pos_aws_tot < pos_cf_tot);

        // Press `s` -> `ProcessSlice::Power` (`sort:rate`): cloudflare.com (60 KB/s) precedes amazonaws.com (30 KB/s)!
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(app.proc_slice, ProcessSlice::Power);
        let rate_lines = render_screen(&mut app, 130, 75);
        let pos_cf_rate = rate_lines
            .iter()
            .position(|l| l.contains("⇄ cloudflare.com"))
            .unwrap();
        let pos_aws_rate = rate_lines
            .iter()
            .position(|l| l.contains("⇄ amazonaws.com"))
            .unwrap();
        assert!(
            pos_cf_rate < pos_aws_rate,
            "in rate slice, 60 KB/s cloudflare.com must sort above 30 KB/s amazonaws.com"
        );

        // Press `s` again -> `ProcessSlice::Name` (`sort:name`): alphabetical A–Z
        // (`apsd` precedes `Cursor`, and `amazonaws.com` < `cloudflare.com` < `github.com`)!
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(app.proc_slice, ProcessSlice::Name);
        let name_lines = render_screen(&mut app, 130, 95);
        assert!(
            name_lines.iter().any(|l| l.contains("by name")),
            "expected 'by name' in header: {name_lines:#?}"
        );
        let pos_apsd_name = app
            .row_labels_cache
            .iter()
            .position(|l| l.starts_with("apsd (pid 379)"))
            .unwrap();
        let pos_cursor_name = app
            .row_labels_cache
            .iter()
            .position(|l| l.starts_with("Cursor") && l.contains("2 procs)"))
            .unwrap();
        assert!(
            pos_apsd_name < pos_cursor_name,
            "in name slice, case-insensitive A–Z must put apsd before Cursor"
        );
        let pos_aws_name = name_lines
            .iter()
            .position(|l| l.contains("⇄ amazonaws.com"))
            .unwrap();
        let pos_cf_name = name_lines
            .iter()
            .position(|l| l.contains("⇄ cloudflare.com"))
            .unwrap();
        let pos_gh_name = name_lines
            .iter()
            .position(|l| l.contains("⇄ github.com"))
            .unwrap();
        assert!(pos_aws_name < pos_cf_name && pos_cf_name < pos_gh_name);

        // Full cursor sweep across EVERY row (including all AppGroup, per-PID, and per-host Rx/Tx rows):
        // Calling `render_screen` after EVERY keypress ensures `rebuild_visible_rows` never snaps
        // the cursor back onto a parent row!
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        let _ = render_screen(&mut app, 130, 75);
        let usable_indices: Vec<usize> = (0..app.total_rows)
            .filter(|&i| !app.row_is_sep[i])
            .collect();
        assert_eq!(app.cursor, usable_indices[0]);
        for &expected_idx in usable_indices.iter().skip(1) {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            let _ = render_screen(&mut app, 130, 75);
            assert_eq!(
                app.cursor,
                expected_idx,
                "cursor got stuck or snapped at row {} ({:?})",
                expected_idx,
                app.row_labels_cache.get(expected_idx)
            );
        }
        for &expected_idx in usable_indices.iter().rev().skip(1) {
            app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            let _ = render_screen(&mut app, 130, 75);
            assert_eq!(app.cursor, expected_idx);
        }

        // Live domain filter (`/github`) matches processes by remote endpoint hostname!
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "github".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let filtered = render_screen(&mut app, 130, 45);
        assert!(filtered.iter().any(|l| l.contains("Cursor")));
        assert!(!filtered.iter().any(|l| l.contains("apsd (pid 379)")));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Session reset (`r`) baselines per-endpoint cumulative bytes too!
        app.proc_slice = ProcessSlice::Cumulative;
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        let after_reset = render_screen(&mut app, 130, 45);
        assert!(
            after_reset
                .iter()
                .any(|l| l.contains("(no process network I/O in this session)")),
            "reset in Cumulative slice should zero prior endpoint bytes cleanly"
        );
    }

    #[test]
    fn slot_recycling_zero_pruning_uniform_compression_and_window_resize_prevent_unbounded_growth()
    {
        use std::sync::Arc;
        let mut app = App::new(250);

        // 1. Churn 1,000 short-lived processes + groups + network endpoints sequentially:
        //    allocated slots MUST recycle in O(1) without unbounded `Box::leak` growth!
        for wave in 0..1000i32 {
            let root = 10_000 + wave * 2;
            let child = root + 1;
            let mut m = Metrics::default();
            m.process_candidates = Arc::new(vec![
                ProcessPower {
                    pid: root,
                    ppid: 1,
                    group_root_pid: root,
                    group_root_name: "ephemeral-build".into(),
                    name: "cargo".into(),
                    power_w: 1.5,
                    energy_mj: 500.0,
                    phys_mem_bytes: 32 * 1024 * 1024,
                    net_rx_bps: 4_096.0,
                    session_net_rx_bytes: 8_192,
                    net_endpoints: vec![NetEndpoint {
                        host: format!("edge-{wave}.example.com"),
                        rx_bps: 4_096.0,
                        tx_bps: 0.0,
                        session_rx_bytes: 8_192,
                        session_tx_bytes: 0,
                    }],
                    alive: true,
                    ..Default::default()
                },
                ProcessPower {
                    pid: child,
                    ppid: root,
                    group_root_pid: root,
                    group_root_name: "ephemeral-build".into(),
                    name: "rustc".into(),
                    power_w: 2.0,
                    energy_mj: 800.0,
                    phys_mem_bytes: 64 * 1024 * 1024,
                    alive: true,
                    ..Default::default()
                },
            ]);
            app.update(m);
        }
        // Final wave clears all ephemeral processes:
        app.update(Metrics::default());

        let (alloc_p, alloc_g, alloc_e) = app.session.allocated_slot_totals();
        let (act_p, act_g, act_e) = app.session.active_slot_totals();
        assert_eq!(
            (act_p, act_g, act_e),
            (0, 0, 0),
            "all dead slots must evict"
        );
        assert!(
            alloc_p <= 4 && alloc_g <= 2 && alloc_e <= 4,
            "expected slot reuse across 1,000 waves, got allocated=({alloc_p}, {alloc_g}, {alloc_e})"
        );

        // 2. Constant RAM stays in `HistoryBuf::Uniform` (0 heap VecDeque), and transient
        //    power that decays back to 0.0 across `max_history_len` ticks is pruned completely!
        let mut app2 = App::new(250);
        let cap = app2.session.max_history_len();
        for tick in 0..(cap + 8) {
            let mut m = Metrics::default();
            m.process_candidates = Arc::new(vec![ProcessPower {
                pid: 777,
                ppid: 1,
                name: "daemon".into(),
                power_w: if tick == 0 { 2.5 } else { 0.0 },
                energy_mj: 250.0,
                phys_mem_bytes: 16 * 1024 * 1024,
                alive: true,
                ..Default::default()
            }]);
            app2.update(m);
        }
        let pkey = app2.session.proc_key_for(777);
        let mkey = app2.session.proc_sub_key(777, 8);
        assert!(
            !app2.session.history.contains_key(pkey),
            "all-zero decayed process series must be pruned from history"
        );
        assert!(
            matches!(
                app2.session.history.get(mkey),
                Some(HistoryBuf::Uniform { .. })
            ),
            "unchanging process RAM must stay in zero-heap HistoryBuf::Uniform"
        );

        // 3. Window resize adapts `max_history_len` and trims samples exceeding new cap!
        let _ = render_screen(&mut app2, 700, 30);
        assert!(app2.session.max_history_len() >= 691);
        for i in 0..700 {
            app2.session.push_history("cpu", (i % 7 + 1) as f64);
        }
        assert!(app2.session.history["cpu"].len() > 500);
        let _ = render_screen(&mut app2, 120, 30);
        let shrunk_cap = app2.session.max_history_len();
        assert!(
            app2.session.history["cpu"].len() <= shrunk_cap,
            "shrinking window back to standard width must trim excess history immediately"
        );
    }

    #[test]
    fn interactive_scroll_tab_switch_and_click_latency_quality_gate() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use std::sync::Arc;

        // Build a heavy realistic 550-process Mac workload (multi-window apps,
        // system worker pools, network endpoints, USB-PD profiles, SoC cores).
        let mut procs: Vec<ProcessPower> = Vec::with_capacity(550);
        for w in 0..40i32 {
            let pid = 5000 + w;
            procs.push(ProcessPower {
                pid,
                ppid: if w == 0 { 1 } else { 5000 },
                group_root_pid: 5000,
                group_root_name: "Cursor".into(),
                name: if w == 0 {
                    "Cursor".into()
                } else {
                    "Cursor Helper".into()
                },
                context: format!("ws-{} · ext-host", w % 5),
                window_count: u16::from(w == 0),
                power_w: 0.12,
                energy_mj: 400.0 + w as f64 * 10.0,
                phys_mem_bytes: 180 * 1024 * 1024,
                disk_read_bps: 4096.0,
                session_disk_read_bytes: 200_000,
                net_rx_bps: 8192.0,
                session_net_rx_bytes: 500_000,
                net_endpoints: vec![
                    NetEndpoint {
                        host: "github.com".into(),
                        rx_bps: 4096.0,
                        tx_bps: 512.0,
                        session_rx_bytes: 300_000,
                        session_tx_bytes: 40_000,
                    },
                    NetEndpoint {
                        host: "amazonaws.com".into(),
                        rx_bps: 4096.0,
                        tx_bps: 512.0,
                        session_rx_bytes: 200_000,
                        session_tx_bytes: 20_000,
                    },
                ],
                wakeups_per_sec: 15.0,
                session_wakeups: 400,
                alive: true,
                ..Default::default()
            });
        }
        for i in 0..60i32 {
            let pid = 6000 + i;
            procs.push(ProcessPower {
                pid,
                ppid: 1,
                group_root_pid: pid,
                group_root_name: format!("App_{i:02}"),
                name: format!("App_{i:02}"),
                window_count: u16::from(i % 3 == 0),
                power_w: (i % 7) as f32 * 0.08,
                energy_mj: (i % 9) as f64 * 150.0,
                phys_mem_bytes: (40 + i as u64) * 1024 * 1024,
                disk_write_bps: if i % 2 == 0 { 2048.0 } else { 0.0 },
                session_disk_write_bytes: if i % 2 == 0 { 100_000 } else { 0 },
                net_rx_bps: if i % 3 == 0 { 2048.0 } else { 0.0 },
                session_net_rx_bytes: if i % 3 == 0 { 150_000 } else { 0 },
                wakeups_per_sec: if i % 2 == 1 { 8.0 } else { 0.0 },
                session_wakeups: if i % 2 == 1 { 120 } else { 0 },
                alive: true,
                ..Default::default()
            });
        }
        for i in 0..450i32 {
            procs.push(ProcessPower {
                pid: 10_000 + i,
                ppid: 10_000,
                group_root_pid: 10_000,
                group_root_name: "LegacyImporterHost".into(),
                name: "LegacyImporterHost".into(),
                phys_mem_bytes: 4 * 1024 * 1024,
                alive: true,
                ..Default::default()
            });
        }

        let mut app = App::new(250);
        for tick in 0..20 {
            let mut m = Metrics::default();
            m.sys_power_w = 24.0 + (tick % 5) as f32;
            m.all_procs_power_w = 9.5;
            m.all_procs_energy_mj = 40_000.0;
            m.all_procs_disk_bps = 120_000.0;
            m.all_procs_disk_bytes = 9_000_000;
            m.all_procs_net_bps = 350_000.0;
            m.all_procs_net_bytes = 25_000_000;
            m.all_procs_wakeups_per_sec = 900.0;
            m.all_procs_wakeups = 30_000;
            m.mem_used_gb = 64.0;
            m.dram_gb = 128;
            m.process_candidates = Arc::new(procs.clone());
            app.update(m);
        }

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(136, 45)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();

        let percentile_us = |samples: &mut [u128], pct: usize| -> u128 {
            samples.sort_unstable();
            samples[(samples.len() * pct / 100).min(samples.len() - 1)]
        };

        // 1. Rapid keyboard + mouse-wheel scrolling (200 frames): must hit cached rows (0 rebuilds)!
        let mut scroll_us = Vec::with_capacity(200);
        for step in 0..200 {
            let t0 = Instant::now();
            match step % 6 {
                0..=2 => {
                    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
                }
                3 => {
                    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
                }
                4 => {
                    app.handle_mouse(MouseEvent {
                        kind: MouseEventKind::ScrollUp,
                        column: 30,
                        row: 15,
                        modifiers: KeyModifiers::NONE,
                    });
                }
                _ => {
                    app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
                }
            }
            term.draw(|f| app.draw(f)).unwrap();
            scroll_us.push(t0.elapsed().as_micros());
        }
        let scroll_p50 = percentile_us(&mut scroll_us, 50);
        let scroll_p95 = percentile_us(&mut scroll_us, 95);

        // 2. Select zero-disk `App_01` (pid 6001) on Memory tab and rapidly switch across all 5 tabs
        //    + sort slices (100 frames), verifying selection NEVER drops and p95 stays instantaneous!
        app.sw_mode = SoftwareMode::Memory;
        term.draw(|f| app.draw(f)).unwrap();
        let target_idx = app
            .row_pids_cache
            .iter()
            .position(|&p| p == Some(6001))
            .expect("App_01 visible on Memory tab");
        app.cursor = target_idx;
        app.sync_cursor_key();

        let mut tab_us = Vec::with_capacity(100);
        for step in 0..100 {
            let t0 = Instant::now();
            let ch = match step % 6 {
                0 => '1',
                1 => '2',
                2 => '3',
                3 => '4',
                4 => '5',
                _ => 's',
            };
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            term.draw(|f| app.draw(f)).unwrap();
            tab_us.push(t0.elapsed().as_micros());
            assert_eq!(
                app.row_pids_cache[app.cursor],
                Some(6001),
                "selected process dropped during rapid tab/sort storm at step {step}"
            );
        }
        let tab_p50 = percentile_us(&mut tab_us, 50);
        let tab_p95 = percentile_us(&mut tab_us, 95);

        // 3. Rapid mouse clicking across different visible rows & disclosure triangles (150 frames)
        let mut click_us = Vec::with_capacity(150);
        for step in 0..150 {
            let row_y = app.tree_data_y + 2 + (step as u16 % 22);
            let col_x = if step % 7 == 0 { 4 } else { 28 };
            let t0 = Instant::now();
            app.handle_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col_x,
                row: row_y,
                modifiers: KeyModifiers::NONE,
            });
            term.draw(|f| app.draw(f)).unwrap();
            click_us.push(t0.elapsed().as_micros());
        }
        let click_p50 = percentile_us(&mut click_us, 50);
        let click_p95 = percentile_us(&mut click_us, 95);

        // 4. Dedicated Mouse-Wheel Trackpad Scrolling + Real ANSI `CrosstermBackend`
        //    Escape-Sequence Serialization Benchmark (300 continuous wheel frames):
        struct BenchAnsiBackend {
            inner: ratatui::backend::CrosstermBackend<std::io::BufWriter<std::io::Sink>>,
        }
        impl ratatui::backend::Backend for BenchAnsiBackend {
            type Error = std::io::Error;

            fn clear_region(
                &mut self,
                clear_type: ratatui::backend::ClearType,
            ) -> std::io::Result<()> {
                self.inner.clear_region(clear_type)
            }

            fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
            where
                I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
            {
                self.inner.draw(content)
            }
            fn hide_cursor(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn show_cursor(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn get_cursor_position(&mut self) -> std::io::Result<ratatui::layout::Position> {
                Ok(ratatui::layout::Position::new(0, 0))
            }
            fn set_cursor_position<P: Into<ratatui::layout::Position>>(
                &mut self,
                _: P,
            ) -> std::io::Result<()> {
                Ok(())
            }
            fn clear(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn size(&self) -> std::io::Result<ratatui::layout::Size> {
                Ok(ratatui::layout::Size::new(136, 45))
            }
            fn window_size(&mut self) -> std::io::Result<ratatui::backend::WindowSize> {
                Ok(ratatui::backend::WindowSize {
                    columns_rows: ratatui::layout::Size::new(136, 45),
                    pixels: ratatui::layout::Size::new(0, 0),
                })
            }
            fn flush(&mut self) -> std::io::Result<()> {
                ratatui::backend::Backend::flush(&mut self.inner)
            }
        }

        app.sw_mode = SoftwareMode::Memory;
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        let mut ansi_term = ratatui::Terminal::new(BenchAnsiBackend {
            inner: ratatui::backend::CrosstermBackend::new(std::io::BufWriter::with_capacity(
                256 * 1024,
                std::io::sink(),
            )),
        })
        .unwrap();
        ansi_term.draw(|f| app.draw(f)).unwrap();
        assert_eq!(app.tree_scroll, 0);

        // Verify the very first mouse-wheel tick scrolls `tree_scroll` immediately (0 dead-zone)!
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 40,
            row: 15,
            modifiers: KeyModifiers::NONE,
        });
        ansi_term.draw(|f| app.draw(f)).unwrap();
        assert_eq!(
            app.tree_scroll, 3,
            "first mouse wheel tick must scroll viewport immediately without dead-zone"
        );

        let mut wheel_ansi_us = Vec::with_capacity(300);
        let wheel_wall_t0 = Instant::now();
        for step in 0..300 {
            let kind = if (step / 25) % 2 == 0 {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            };
            let t0 = Instant::now();
            app.handle_mouse(MouseEvent {
                kind,
                column: 40,
                row: 15,
                modifiers: KeyModifiers::NONE,
            });
            ansi_term.draw(|f| app.draw(f)).unwrap();
            wheel_ansi_us.push(t0.elapsed().as_micros());
        }
        let wheel_wall_s = wheel_wall_t0.elapsed().as_secs_f64().max(1e-6);
        let wheel_fps = 300.0 / wheel_wall_s;
        let wheel_p50 = percentile_us(&mut wheel_ansi_us, 50);
        let wheel_p95 = percentile_us(&mut wheel_ansi_us, 95);

        eprintln!(
            "[UI perf gate] 550 procs · key-scroll p50={scroll_p50}µs p95={scroll_p95}µs | mouse-wheel+ANSI p50={wheel_p50}µs p95={wheel_p95}µs ({wheel_fps:.0} FPS) | tab-switch p50={tab_p50}µs p95={tab_p95}µs | click p50={click_p50}µs p95={click_p95}µs"
        );

        // Enforce strict sub-millisecond / low-ms budgets in `--release` (run explicitly
        // in `.github/workflows/ci.yml`), and generous anti-hang ceilings in unoptimized
        // parallel debug test runs (`opt-level = 0`).
        let (scroll_budget, wheel_ansi_budget, click_budget, tab_budget): (u128, u128, u128, u128) =
            if cfg!(debug_assertions) {
                (50_000, 80_000, 120_000, 200_000)
            } else {
                (2_500, 4_000, 3_500, 8_000)
            };
        assert!(
            scroll_p95 <= scroll_budget,
            "rapid scroll regression: p95={scroll_p95}µs exceeded {scroll_budget}µs"
        );
        assert!(
            wheel_p95 <= wheel_ansi_budget,
            "mouse-wheel ANSI render regression: p95={wheel_p95}µs exceeded {wheel_ansi_budget}µs ({wheel_fps:.0} FPS)"
        );
        assert!(
            click_p95 <= click_budget,
            "rapid row click regression: p95={click_p95}µs exceeded {click_budget}µs"
        );
        assert!(
            tab_p95 <= tab_budget,
            "rapid tab switch regression: p95={tab_p95}µs exceeded {tab_budget}µs"
        );
    }

    #[test]
    fn expand_all_hardware_and_software_subtrees_epistemic_and_narrow_layout_invariants() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
        m.dram_gb = 64;
        m.mem_used_gb = 42.5;
        m.gpu_cores = 32;
        m.swap_in_bps = 512.0 * 1024.0;
        m.swap_out_bps = 128.0 * 1024.0;
        m.mem_pressure = MemPressure::Warn;
        m.thermal_pressure = ThermalPressure::Fair;
        m.cpu_tier_names = vec!["Performance".into(), "Super".into()];
        m.cpu_usage_pct = vec![40.0, 50.0, 75.0, 85.0];
        m.cpu_high_tier = vec![false, false, true, true];
        m.sys_power_w = 40.0;
        m.adapter.connected = true;
        m.adapter.watts = 96;
        m.adapter.voltage_mv = 20_000;
        m.adapter.current_ma = 4_800;
        m.adapter_power_w = 45.0;
        m.battery.present = true;
        m.battery.external_connected = true;
        m.battery.max_capacity = 100;
        m.battery.percent = 85.0;
        m.battery.drain_w = -5.0;
        m.battery.health_pct = 94.0;
        m.battery.cycle_count = 120;
        m.battery.capacity_wh = 72.4;

        m.soc.ecpu_clusters = vec![CpuCluster {
            name: "PCluster".into(),
            total_w: 2.0,
            cores: vec![
                CpuCore {
                    name: "ECPU_0".into(),
                    watts: 1.1,
                },
                CpuCore {
                    name: "ECPU_1".into(),
                    watts: 0.9,
                },
            ],
        }];
        m.soc.pcpu_cluster = CpuCluster {
            name: "SCluster".into(),
            total_w: 6.0,
            cores: vec![
                CpuCore {
                    name: "PACC_0".into(),
                    watts: 3.2,
                },
                CpuCore {
                    name: "PACC_1".into(),
                    watts: 2.8,
                },
            ],
        };
        m.soc.cores_estimated = true;
        m.soc.cpu_w = 8.0;
        m.soc.gpu_w = 5.0;
        m.soc.gpu_util_device = 62;
        m.soc.gpu_util_renderer = 58;
        m.soc.gpu_util_tiler = 21;
        m.soc.gpu_freq_mhz = 1100;
        m.soc.ane_w = 0.6;
        m.soc.ane_parts = vec![("ANE0".into(), 0.4), ("ANE1".into(), 0.2)];
        m.soc.dram_w = 2.0;
        m.soc.gpu_sram_w = 0.2;
        m.soc.media_w = 0.15;
        m.soc.isp_w = 0.08;
        m.soc.display_soc_w = 0.3;
        m.soc.display_ext_w = 0.4;
        m.soc.pcie_w = 0.25;
        m.soc.fabric_w = 1.5;
        m.soc.compute_total();

        m.smc_rails.vrm_input_w = m.soc.total_w + 3.5;
        m.smc_rails.soc_vrm_w = 10.0;
        m.smc_rails.mvr_3v8_w = 5.0;
        m.smc_rails.pmic_master_w = 4.0;
        m.smc_rails.pmic_slave_w = 2.98;
        m.smc_rails.ssd_rail_w = 0.9;
        m.smc_rails.ssd_bank0_w = 0.5;
        m.smc_rails.ssd_bank1_w = 0.4;
        m.smc_rails.rail_5v_w = 1.2;

        m.display.available = true;
        m.display.diagonal_inches = 16.0;
        m.display.brightness_pct = 70.0;
        m.display.nits = 500.0;
        m.display.peak_nits = 1600.0;
        m.display.refresh_hz = 120.0;
        m.backlight_power_w = 2.8;
        m.disk.read_bytes_per_sec = 4.0 * 1024.0 * 1024.0;
        m.disk.write_bytes_per_sec = 2.0 * 1024.0 * 1024.0;

        m.ethernet.connected = true;
        m.ethernet.interface_name = "en7".into();
        m.ethernet.link_speed_mbps = 2500;
        m.eth_network.bytes_in_per_sec = 128.0 * 1024.0;
        m.eth_network.bytes_out_per_sec = 64.0 * 1024.0;

        m.wifi.connected = true;
        m.wifi.interface_name = "en0".into();
        m.wifi.rssi_dbm = -52;
        m.wifi.noise_dbm = -92;
        m.wifi.phy_mode = "802.11ax".into();
        m.wifi.channel = "149".into();
        m.wifi.tx_rate_mbps = 1200.0;
        m.wifi_network.bytes_in_per_sec = 256.0 * 1024.0;
        m.wifi_network.bytes_out_per_sec = 32.0 * 1024.0;

        m.bluetooth_devices.push(BluetoothDevice {
            name: "Magic Trackpad".into(),
            minor_type: "Trackpad".into(),
            batteries: vec![(String::new(), "91%".into())],
            connected: true,
        });
        m.bluetooth_power_w = 0.02;

        m.usb_devices = vec![
            UsbDevice {
                name: "Thunderbolt Hub".into(),
                speed: 4,
                power_ma: Some(500),
                location_id: 0x0110_0000,
                parent_location_id: 0,
                ..Default::default()
            },
            UsbDevice {
                name: "NVMe Enclosure".into(),
                speed: 5,
                power_ma: Some(900),
                location_id: 0x0111_0000,
                parent_location_id: 0x0110_0000,
                bytes_read: 10 * 1024 * 1024,
                bytes_written: 4 * 1024 * 1024,
                ..Default::default()
            },
        ];
        m.usb_power_per_port = vec![UsbPortPower {
            port_index: 3,
            power_w: 0.75,
            sourcing: true,
            location_id: 0x0990_0000,
        }];
        m.cumulative
            .usb_device_rates
            .insert(0x0111_0000, (2.0 * 1024.0 * 1024.0, 1024.0 * 1024.0));

        m.fans = vec![
            FanInfo {
                id: 0,
                name: "Left Fan".into(),
                actual_rpm: 2400.0,
                min_rpm: 1200.0,
                max_rpm: 5800.0,
                estimated_power_w: 0.12,
                smc_power_w: None,
            },
            FanInfo {
                id: 1,
                name: "Right Fan".into(),
                actual_rpm: 2450.0,
                min_rpm: 1200.0,
                max_rpm: 5800.0,
                estimated_power_w: 0.13,
                smc_power_w: Some(0.14),
            },
        ];
        m.audio.device_active = true;
        m.audio.playing = true;
        m.audio.volume_pct = Some(50.0);
        m.audio.estimated_power_w = 0.30;
        m.keyboard.brightness_pct = 40.0;
        m.keyboard.estimated_power_w = 0.08;
        m.temperatures = vec![
            TempSensor {
                key: "Ts0P".into(),
                category: "Trackpad".into(),
                value_celsius: 31.0,
                stale: false,
            },
            TempSensor {
                key: "Ts1P".into(),
                category: "Trackpad".into(),
                value_celsius: 32.0,
                stale: false,
            },
            TempSensor {
                key: "TH0a".into(),
                category: "SSD".into(),
                value_celsius: 41.0,
                stale: false,
            },
            TempSensor {
                key: "TH1a".into(),
                category: "SSD".into(),
                value_celsius: 42.0,
                stale: false,
            },
        ];

        m.all_procs_power_w = 4.2;
        m.all_procs_energy_mj = 12_000.0;
        m.top_processes = vec![
            ProcessPower {
                pid: 900,
                ppid: 1,
                group_root_pid: 900,
                group_root_name: "Studio".into(),
                name: "Studio".into(),
                window_count: 2,
                power_w: 2.5,
                pcpu_power_w: 1.2,
                ecpu_power_w: 0.3,
                gpu_power_w: 0.6,
                dram_power_w: 0.25,
                ssd_power_w: 0.15,
                energy_mj: 8_000.0,
                pcpu_energy_mj: 4_000.0,
                ecpu_energy_mj: 1_000.0,
                gpu_energy_mj: 2_000.0,
                dram_energy_mj: 600.0,
                ssd_energy_mj: 400.0,
                phys_mem_bytes: 2 * 1024 * 1024 * 1024,
                peak_mem_bytes: 3 * 1024 * 1024 * 1024,
                session_pageins: 1_450,
                disk_read_bps: 512.0 * 1024.0,
                disk_write_bps: 256.0 * 1024.0,
                session_disk_read_bytes: 8 * 1024 * 1024,
                session_disk_write_bytes: 4 * 1024 * 1024,
                net_rx_bps: 128.0 * 1024.0,
                net_tx_bps: 32.0 * 1024.0,
                session_net_rx_bytes: 2 * 1024 * 1024,
                session_net_tx_bytes: 512 * 1024,
                net_endpoints: vec![NetEndpoint {
                    host: "api.github.com".into(),
                    rx_bps: 128.0 * 1024.0,
                    tx_bps: 32.0 * 1024.0,
                    session_rx_bytes: 2 * 1024 * 1024,
                    session_tx_bytes: 512 * 1024,
                }],
                wakeups_per_sec: 320.0,
                session_wakeups: 9_600,
                alive: true,
                ..Default::default()
            },
            ProcessPower {
                pid: 901,
                ppid: 900,
                group_root_pid: 900,
                group_root_name: "Studio".into(),
                name: "Studio Worker".into(),
                context: "proj-alpha · Renderer".into(),
                power_w: 1.7,
                pcpu_power_w: 1.0,
                gpu_power_w: 0.7,
                energy_mj: 4_000.0,
                pcpu_energy_mj: 2_500.0,
                gpu_energy_mj: 1_500.0,
                phys_mem_bytes: 512 * 1024 * 1024,
                session_pageins: 200,
                net_rx_bps: 64.0 * 1024.0,
                session_net_rx_bytes: 1024 * 1024,
                net_endpoints: vec![NetEndpoint {
                    host: "apple.com".into(),
                    rx_bps: 64.0 * 1024.0,
                    tx_bps: 0.0,
                    session_rx_bytes: 1024 * 1024,
                    session_tx_bytes: 0,
                }],
                wakeups_per_sec: 80.0,
                session_wakeups: 2_400,
                alive: true,
                ..Default::default()
            },
        ];

        let mut app = App::new(250);
        app.update(m.clone());
        // Advance cumulative counters (`vrm_input_wh` > SoC Wh) and verify Kirchhoff conservation:
        m.cumulative.sys_wh = 0.400;
        m.cumulative.cpu_wh = 0.080;
        m.cumulative.gpu_wh = 0.050;
        m.cumulative.ane_wh = 0.006;
        m.cumulative.dram_wh = 0.020;
        m.cumulative.fabric_wh = 0.015;
        m.cumulative.vrm_input_wh = 0.215;
        // The SoC energy over the time the VRM input was integrated: all of it.
        m.cumulative.vrm_soc_wh = m.cumulative.soc_all_wh();
        m.cumulative.backlight_wh = 0.028;
        m.cumulative.ssd_smc_wh = 0.009;
        m.all_procs_energy_mj = 24_000.0;
        m.top_processes[0].energy_mj = 16_000.0;
        m.top_processes[1].energy_mj = 8_000.0;
        app.update(m);

        // Expand ALL subtrees (`+`) and render a tall viewport so every Hardware + Software row renders!
        app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
        let lines = render_screen(&mut app, 136, 95);
        let joined = lines.join("\n");

        assert!(joined.contains("ECPU_0") && joined.contains("≈1.100 W"));
        assert!(joined.contains("PACC_0") && joined.contains("≈3.200 W"));
        assert!(joined.contains("ANE0") && joined.contains("GPU SRAM (SLC)"));
        assert!(joined.contains("Media Engine") && joined.contains("Camera (ISP)"));
        assert!(joined.contains("Display Engine (SoC)") && joined.contains("External Display"));
        assert!(joined.contains("SSD Bank 0") && joined.contains("SSD Bank 1"));
        assert!(joined.contains("Ethernet (en7, 2.5 Gbps)"));
        assert!(joined.contains("WiFi (en0, -52 dBm, 802.11ax, ch149)"));
        assert!(joined.contains("NVMe Enclosure") && joined.contains("Port 3 (unidentified)"));
        assert!(joined.contains("5V System Rail (IO)") && joined.contains("≈"));
        assert!(joined.contains("Sensor 0 (Ts0P)") && joined.contains("Sensor 1 (Ts1P)"));
        assert!(
            lines.iter().any(|l| l.contains("Rest of System")
                && l.contains("≈")
                && !l.contains("≈0.00 mWh")),
            "Rest of System must show positive ≈mWh from phase-lag-free vrm_input_wh"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("All Processes") && l.contains("≈4.200 W")),
            "All Processes power must carry ≈ prefix"
        );

        // Walk all remaining Software tabs while expanded (testing swp non-collision, VM Page-ins,
        // subfolder Disk/Net/Wakeups, flat PID mode `g`, and sort slices `s`):
        for key in ['2', '3', '4', '5'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
            let tab_lines = render_screen(&mut app, 136, 115).join("\n");
            if key == '2' {
                assert!(
                    tab_lines.contains("swp 640K/s") && tab_lines.contains("42.5/64 GB"),
                    "swap rate must never collide into Used RAM column: {tab_lines}"
                );
                assert!(tab_lines.contains("VM Page-ins"));
            }
            if key == '4' {
                assert!(
                    tab_lines.contains("⇄ api.github.com") && tab_lines.contains("⇄ apple.com")
                );
            }
        }

        // Flat PID mode (`g`) + sort cycling (`s`) + narrow terminal (`compact_tab_label`) + report (`y`):
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let narrow = render_screen(&mut app, 68, 30).join("\n");
        assert!(
            narrow.contains("Pwr¹"),
            "narrow terminal uses compact_tab_label"
        );

        let report = app.format_session_report();
        assert!(
            report.contains("Studio (pid 900): ≈2.500 W, ≈"),
            "session report must carry ≈ provenance on processes: {report}"
        );

        // Collapse all (`-`) restores compact tree cleanly:
        app.handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));
        let collapsed_lines = render_screen(&mut app, 136, 35);
        assert!(collapsed_lines.len() == 35);
    }

    /// Puts the cursor on the first row whose label contains `needle`.
    fn select_row(app: &mut App, needle: &str) {
        let idx = app
            .row_labels_cache
            .iter()
            .position(|label| label.contains(needle))
            .unwrap_or_else(|| panic!("no row {needle:?} in {:#?}", app.row_labels_cache));
        app.cursor = idx;
        app.sync_cursor_key();
    }

    /// The row of the tree whose label contains `needle`.
    fn row_with<'a>(app: &'a App, needle: &str) -> &'a TreeRow {
        app.cached_rows
            .iter()
            .find(|r| r.label.contains(needle))
            .unwrap_or_else(|| panic!("no row {needle:?} in {:#?}", app.row_labels_cache))
    }

    fn chord(app: &mut App, ch: char, modifiers: crossterm::event::KeyModifiers) -> bool {
        use crossterm::event::{KeyCode, KeyEvent};
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), modifiers))
    }

    #[test]
    fn chords_with_ctrl_alt_or_cmd_are_not_macpows_plain_keys() {
        use crossterm::event::KeyModifiers as Mod;

        let mut child = Sleeper::spawn();
        let pid = child.pid();
        let started = crate::process_utils::process_start_abstime(pid).unwrap();
        let mut app = app_with_process_selected(pid, started);

        // Ctrl+X is not `x`: no SIGTERM prompt.
        assert!(!chord(&mut app, 'x', Mod::CONTROL));
        assert!(app.confirm_kill.is_none());
        // With the prompt up, Ctrl+Y is not `y`: nothing is sent, and the
        // prompt stays for a real answer.
        press(&mut app, 'x');
        assert!(!chord(&mut app, 'y', Mod::CONTROL));
        assert!(app.confirm_kill.is_some() && child.is_running());
        press(&mut app, 'n');

        // Ctrl+R and Cmd+R do not reset the session, Alt+Q does not quit.
        for modifiers in [
            Mod::CONTROL,
            Mod::SUPER,
            Mod::ALT,
            Mod::CONTROL | Mod::SHIFT,
        ] {
            assert!(!chord(&mut app, 'r', modifiers));
            assert!(!chord(&mut app, 'q', modifiers), "{modifiers:?}+q quit");
        }
        assert!(!toast_text(&app).contains("reset"), "{}", toast_text(&app));

        // Shift is part of the character, and Ctrl+C still quits.
        assert!(chord(&mut app, 'Q', Mod::SHIFT));
        assert!(chord(&mut app, 'c', Mod::CONTROL));
        assert!(child.is_running());
    }

    #[test]
    fn a_range_of_temperatures_with_a_stale_reading_is_marked() {
        let sensor = |key: &str, category: &str, celsius: f32, stale: bool| TempSensor {
            key: key.into(),
            category: category.into(),
            value_celsius: celsius,
            stale,
        };
        let mut m = bare_machine();
        m.gpu_cores = 8;
        m.temperatures = vec![
            sensor("Tg0a", "GPU", 51.0, false),
            sensor("Tg0b", "GPU", 58.0, true),
            sensor("Tm0a", "Memory", 44.0, false),
            sensor("Tm0b", "Memory", 47.0, false),
        ];
        m.soc.dram_w = 1.0;
        m.soc.compute_total();
        let lines = expanded_screen(&m, &m);
        // One of the two GPU sensors could not be read this time: the range
        // is marked like a single stale reading is, `~`.
        assert!(line_with(&lines, "GPU (8 cores").contains("~51–58°C"));
        let dram = line_with(&lines, "DRAM");
        assert!(dram.contains("44–47°C") && !dram.contains('~'), "{dram}");
    }

    #[test]
    fn a_new_terminal_size_is_drawn_while_paused() {
        let mut app = App::new(250);
        app.update(bare_machine());
        press(&mut app, 'p');
        assert!(app.take_dirty());
        // Paused: the periodic refresh draws nothing ...
        app.mark_dirty();
        assert!(!app.take_dirty());
        // ... but a resize does, or the old frame stays on screen cut off.
        app.on_resize();
        assert!(app.take_dirty());
    }

    #[test]
    fn help_does_not_open_where_it_cannot_be_drawn() {
        let mut app = App::new(250);
        app.update(bare_machine());

        // Too small for the overlay: the key says so and changes no mode.
        render_screen(&mut app, 30, 10);
        press(&mut app, '?');
        assert!(!app.show_help);
        assert!(toast_text(&app).contains("38×12"), "{}", toast_text(&app));
        press(&mut app, 'j'); // keys still work
        assert!(!app.show_help);

        // Large enough: it opens, and swallows other keys while it is up.
        render_screen(&mut app, 120, 40);
        press(&mut app, '?');
        assert!(app.show_help);
        // Shrunk under the open overlay: help is left, not kept invisibly.
        render_screen(&mut app, 30, 10);
        assert!(!app.show_help);
    }

    #[test]
    fn question_mark_explains_the_selected_process_next_to_its_documentation() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        let has = |lines: &[String], text: &str| lines.iter().any(|l| l.contains(text));

        let mut app = app_with_process_selected(4242, 77);
        press(&mut app, '?');
        assert!(app.show_help);
        let lines = render_screen(&mut app, 136, 40);
        // Left: the process. Right: where its numbers come from.
        assert!(has(&lines, "┌ sleep (pid 4242) ─"), "{lines:#?}");
        let pid_line = lines
            .iter()
            .find(|l| l.contains("PID"))
            .expect("a PID line");
        assert!(pid_line.contains("4242"), "{pid_line}");
        let split = pid_line.find('│').map(|at| pid_line[at + 3..].find('│'));
        assert!(matches!(split, Some(Some(_))), "two columns: {pid_line}");
        for text in [
            "This row",
            "Process",
            "Power now",
            "How these numbers are made",
            "This row is an estimate",
            "ri_energy_nj",
        ] {
            assert!(has(&lines, text), "{text} is missing: {lines:#?}");
        }

        // The text is longer than the panel: it scrolls, and says so.
        assert!(has(&lines, "▼"));
        assert!(!has(&lines, "Keys: moving around"));
        for _ in 0..4 {
            key(&mut app, KeyCode::PageDown);
        }
        let lines = render_screen(&mut app, 136, 40);
        assert!(has(&lines, "▲"));
        assert!(has(&lines, "Keys: moving around"), "{lines:#?}");
        key(&mut app, KeyCode::Home);

        // The cursor still moves, and the panel follows it to another row.
        let on_process = app.cursor;
        key(&mut app, KeyCode::Up);
        assert!(app.show_help);
        assert_ne!(app.cursor, on_process);
        let lines = render_screen(&mut app, 136, 40);
        assert!(!has(&lines, "┌ sleep (pid 4242) ─"));
        key(&mut app, KeyCode::Down);
        assert_eq!(app.cursor, on_process);

        // Keys that act on the selection do nothing behind the panel.
        press(&mut app, 'x');
        assert!(app.confirm_kill.is_none());
        assert!(app.show_help);

        // Too narrow for two columns: one under the other, still all there.
        let lines = render_screen(&mut app, 70, 30);
        assert!(has(&lines, "This row") && has(&lines, "PID"));
        for _ in 0..20 {
            key(&mut app, KeyCode::PageDown);
            render_screen(&mut app, 70, 30);
        }
        let lines = render_screen(&mut app, 70, 30);
        assert!(
            has(&lines, "Keyboard layouts"),
            "the end of the text: {lines:#?}"
        );
        assert!(!has(&lines, "▼"));

        press(&mut app, '?');
        assert!(!app.show_help);
    }

    #[test]
    fn question_mark_on_a_hardware_row_says_where_its_number_comes_from() {
        let mut app = App::new(250);
        app.update(bare_machine());
        render_screen(&mut app, 136, 44);
        // The first row is the whole Mac.
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Home,
            crossterm::event::KeyModifiers::NONE,
        ));
        press(&mut app, '?');
        let lines = render_screen(&mut app, 136, 44);
        let text = lines.join("\n");
        assert!(text.contains("This row is measured"), "{text}");
        assert!(
            text.contains("Whole Mac") && text.contains("PSTR"),
            "{text}"
        );
        assert!(text.contains("Kind"), "{text}");
        assert!(!text.contains("ri_energy_nj"));
    }

    #[test]
    fn eighty_columns_show_all_five_tabs_and_no_dangling_separator() {
        let mut app = App::new(250);
        app.update(bare_machine());
        let header_at = |app: &mut App, width: u16| {
            render_screen(app, width, 30)
                .into_iter()
                .find(|l| l.contains("Software ["))
                .expect("the Software header")
        };
        // The 5th tab used to be cut: "[ Pwr¹ | Mem² | Disk³ | Net⁴ |]".
        let at_80 = header_at(&mut app, 80);
        assert!(at_80.contains("[Pwr¹|Mem²|Disk³|Net⁴|Wake⁵] "), "{at_80}");
        let at_136 = header_at(&mut app, 136);
        assert!(
            at_136.contains("[ Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ ] "),
            "{at_136}"
        );
        // Narrower still: every tab by its number, the active one by name.
        press(&mut app, '5');
        let at_68 = header_at(&mut app, 68);
        assert!(at_68.contains("[¹|²|³|⁴|Wake⁵] "), "{at_68}");
        for width in 40..140 {
            let header = header_at(&mut app, width);
            assert!(
                !header.contains("|]") && !header.contains("| ]"),
                "{width}: {header}"
            );
        }
    }

    #[test]
    fn a_pinned_chart_follows_its_row_under_a_folded_parent() {
        let mut m = bare_machine();
        m.cpu_usage_pct = vec![40.0];
        m.cpu_high_tier = vec![false];
        let mut app = App::new(250);
        app.update(m.clone());
        app.update(m.clone());
        press(&mut app, '+');
        render_screen(&mut app, 136, 60);
        select_row(&mut app, "CPU (1 cores, 40%)");
        press(&mut app, ' ');
        assert_eq!(app.pinned, ["cpu"]);

        // Fold everything: the CPU row leaves the tree, its chart stays.
        press(&mut app, '-');
        m.soc.cpu_w = 5.0;
        m.soc.compute_total();
        m.cpu_usage_pct = vec![90.0];
        app.update(m);
        let lines = render_screen(&mut app, 136, 60);
        assert!(
            !app.row_labels_cache.iter().any(|l| l.contains("CPU (")),
            "the row of a folded parent is not in the tree: {:#?}",
            app.row_labels_cache
        );
        let title = line_with(&lines, "[pinned]");
        // Value and label are those of the new sample, not of the moment
        // the row was last in view.
        assert!(title.contains("CPU (1 cores, 90%)"), "{title}");
        assert!(title.contains("5.000 W"), "{title}");
        // The folded rows are folded still.
        assert!(app.collapsed.contains("soc"));

        // `u` unpins without the row.
        press(&mut app, 'u');
        assert!(app.pinned.is_empty());
        assert!(
            toast_text(&app).starts_with("Unpinned CPU"),
            "{}",
            toast_text(&app)
        );
        press(&mut app, 'u');
        assert_eq!(toast_text(&app), "No pinned chart");
    }

    #[test]
    fn a_row_without_a_series_is_not_pinned() {
        let mut m = bare_machine();
        for key in ["Ts0P", "Ts1P"] {
            m.temperatures.push(TempSensor {
                key: key.into(),
                category: "Trackpad".into(),
                value_celsius: 31.0,
                stale: false,
            });
        }
        let mut app = App::new(250);
        app.update(m);
        press(&mut app, '+');
        render_screen(&mut app, 136, 60);
        select_row(&mut app, "Sensor 0 (Ts0P)");
        press(&mut app, ' ');
        assert!(app.pinned.is_empty(), "{:?}", app.pinned);
        assert_eq!(toast_text(&app), "This row has no chart to pin");
    }

    #[test]
    fn reset_while_paused_counts_from_the_latest_sample() {
        let mut m = bare_machine();
        m.cumulative.sys_wh = 1.0;
        let mut app = App::new(250);
        app.update(m.clone());
        press(&mut app, 'p');
        // Half a watt-hour goes by while the screen is frozen.
        m.cumulative.sys_wh = 1.5;
        app.ingest(m.clone());
        press(&mut app, 'r');
        press(&mut app, 'p');
        m.cumulative.sys_wh = 1.6;
        app.update(m);
        render_screen(&mut app, 136, 40);
        let system = app
            .cached_rows
            .iter()
            .find(|r| r.key == Some("system"))
            .unwrap();
        assert_eq!(
            system.total.trim(),
            "100.00 mWh",
            "the energy of the pause was counted into the new session"
        );
    }

    #[test]
    fn reset_leaves_the_power_readings_on_screen() {
        let mut app = App::new(250);
        app.update(bare_machine());
        app.update(bare_machine());
        press(&mut app, 'r');
        // No new sample yet: the rows still show what is being drawn.
        render_screen(&mut app, 136, 40);
        let system = app
            .cached_rows
            .iter()
            .find(|r| r.key == Some("system"))
            .unwrap();
        assert_eq!(system.current.trim(), "20.000 W");
        assert_eq!(system.total.trim(), "0.00 mWh");
    }

    #[test]
    fn reset_also_zeroes_the_counts_shown_under_a_process_and_a_usb_device() {
        let mut m = bare_machine();
        m.all_procs_power_w = 0.5;
        m.all_procs_energy_mj = 100.0;
        m.top_processes = vec![ProcessPower {
            pid: 900,
            ppid: 1,
            group_root_pid: 900,
            group_root_name: "worker".into(),
            name: "worker".into(),
            power_w: 0.5,
            energy_mj: 100.0,
            phys_mem_bytes: 64 * 1024 * 1024,
            wakeups_per_sec: 10.0,
            pkg_wakeups_per_sec: 4.0,
            session_wakeups: 800,
            session_pkg_wakeups: 500,
            session_pageins: 300,
            alive: true,
            ..Default::default()
        }];
        m.usb_devices = vec![UsbDevice {
            name: "Disk".into(),
            speed: 3,
            location_id: 0x0110_0000,
            bytes_read: 5_000_000,
            bytes_written: 1_000_000,
            ..Default::default()
        }];
        let mut app = App::new(250);
        app.update(m.clone());
        app.update(m.clone());
        press(&mut app, 'r');

        m.top_processes[0].session_wakeups = 830;
        m.top_processes[0].session_pkg_wakeups = 520;
        m.top_processes[0].session_pageins = 310;
        m.usb_devices[0].bytes_read += 2048;
        m.usb_devices[0].bytes_written += 1024;
        app.update(m);

        // Each count is what happened since `r`, like the row above it.
        press(&mut app, '5');
        press(&mut app, '+');
        render_screen(&mut app, 136, 60);
        assert_eq!(row_with(&app, "Core / Timer Interrupts").total, "30");
        assert_eq!(row_with(&app, "Package Deep-Idle Exits").total, "20");
        press(&mut app, '2');
        press(&mut app, '+');
        render_screen(&mut app, 136, 60);
        assert_eq!(row_with(&app, "VM Page-ins").total, "10");
        let usb_read = app.cached_rows.iter().find(|r| r.label == "Read").unwrap();
        let usb_write = app.cached_rows.iter().find(|r| r.label == "Write").unwrap();
        assert_eq!(
            (usb_read.total.as_str(), usb_write.total.as_str()),
            ("2.0 KB", "1.0 KB")
        );
    }

    /// An app of three processes: two busy, one idle that has used energy.
    fn app_with_an_idle_member(idle_energy_mj: f64) -> Metrics {
        let member = |pid: i32, name: &str, power_w: f32, energy_mj: f64| ProcessPower {
            pid,
            ppid: if pid == 900 { 1 } else { 900 },
            group_root_pid: 900,
            group_root_name: "Studio".into(),
            name: name.into(),
            power_w,
            energy_mj,
            phys_mem_bytes: 256 * 1024 * 1024,
            alive: true,
            ..Default::default()
        };
        let mut m = bare_machine();
        m.top_processes = vec![
            member(900, "Studio", 1.0, 2000.0),
            member(901, "Studio Render", 0.5, 1000.0),
            member(902, "Studio Indexer", 0.0, idle_energy_mj),
        ];
        m.all_procs_power_w = 1.5;
        m.all_procs_energy_mj = 3000.0 + idle_energy_mj;
        m
    }

    #[test]
    fn an_apps_totals_cover_the_members_that_quiet_mode_hides() {
        let mut app = App::new(250);
        // The indexer has used 3.6 J and is idle now; the other two have
        // used 2 J and 1 J: 6.6 J, or 1.83 mWh, for the app.
        app.update(app_with_an_idle_member(3600.0));
        app.update(app_with_an_idle_member(3600.0));
        render_screen(&mut app, 136, 40);
        let shown = row_with(&app, "Studio (pid 900").total.clone();
        assert_eq!(shown.trim(), "≈1.83 mWh");

        press(&mut app, 'z'); // quiet: the idle indexer is not listed
        render_screen(&mut app, 136, 40);
        let group = row_with(&app, "Studio (pid 900");
        assert!(group.label.contains("3 procs"), "{}", group.label);
        assert_eq!(group.total, shown, "the app used the energy all the same");
        select_row(&mut app, "Studio (pid 900");
        press(&mut app, 'l');
        render_screen(&mut app, 136, 40);
        assert!(!app.row_labels_cache.iter().any(|l| l.contains("Indexer")));
        assert!(app.row_labels_cache.iter().any(|l| l.contains("Render")));
    }

    /// An app with two workspaces, each with three workers of the same name.
    fn app_with_two_workspaces() -> Metrics {
        let worker = |pid: i32, workspace: &str| ProcessPower {
            pid,
            ppid: 100,
            group_root_pid: 100,
            group_root_name: "StudioApp".into(),
            name: "node".into(),
            context: workspace.into(),
            power_w: 0.1,
            energy_mj: 500.0,
            phys_mem_bytes: 64 * 1024 * 1024,
            alive: true,
            ..Default::default()
        };
        let mut m = bare_machine();
        m.top_processes = vec![ProcessPower {
            pid: 100,
            ppid: 1,
            group_root_pid: 100,
            group_root_name: "StudioApp".into(),
            name: "StudioApp".into(),
            power_w: 0.1,
            energy_mj: 500.0,
            alive: true,
            ..Default::default()
        }];
        for (base, workspace) in [(110, "alpha"), (120, "beta")] {
            m.top_processes
                .extend((0..3).map(|i| worker(base + i, workspace)));
        }
        m.all_procs_power_w = 0.7;
        m.all_procs_energy_mj = 3500.0;
        m
    }

    #[test]
    fn folders_of_the_same_name_under_different_parents_are_rows_of_their_own() {
        let mut app = App::new(250);
        app.update(app_with_two_workspaces());
        press(&mut app, '+');
        render_screen(&mut app, 136, 80);
        let node_folders: Vec<&'static str> = app
            .cached_rows
            .iter()
            .filter(|r| r.label.starts_with("node (3 procs)"))
            .filter_map(|r| r.key)
            .collect();
        assert_eq!(
            node_folders.len(),
            2,
            "one `node` folder per workspace: {:#?}",
            app.row_labels_cache
        );
        assert_ne!(
            node_folders[0], node_folders[1],
            "the two folders shared a row key: they folded together and \
             the cursor could not tell them apart"
        );
        // Folding one leaves the other open.
        app.collapsed.insert(node_folders[0]);
        app.rebuild_visible_rows(false);
        let open_workers = app
            .cached_rows
            .iter()
            .filter(|r| r.label.contains("node") && r.pid.is_some())
            .count();
        assert_eq!(open_workers, 3, "{:#?}", app.row_labels_cache);
    }

    #[test]
    fn a_sub_folder_series_gets_one_value_per_sample_whatever_the_redraw_rate() {
        let m = app_with_two_workspaces();
        let mut app = App::new(250);
        app.update(m.clone());
        press(&mut app, '+');
        render_screen(&mut app, 136, 80);
        let folder_chart = row_with(&app, "alpha (3 procs)")
            .chart_key
            .expect("a sub-folder row has a chart");
        let len = |app: &App| {
            app.session
                .history
                .get(folder_chart)
                .map_or(0, HistoryBuf::len)
        };
        let before = len(&app);
        assert!(before > 0);
        // Three samples and then one frame (`i` at 4x): each of the three
        // has its value, not only the one that was drawn.
        for _ in 0..3 {
            app.ingest(m.clone());
        }
        render_screen(&mut app, 136, 80);
        assert_eq!(len(&app), before + 3);
    }

    #[test]
    fn a_series_gets_a_zero_for_each_tick_it_was_not_fed() {
        const KEY: &str = "test.series.with.a.gap";
        let mut app = App::new(250);
        let tick = |app: &mut App, value: Option<f64>| {
            app.update(Metrics::default());
            if let Some(value) = value {
                app.session.record_sub_once_per_tick(KEY, value);
            }
        };
        tick(&mut app, Some(5.0));
        tick(&mut app, Some(6.0));
        app.session.record_sub_once_per_tick(KEY, 9.0); // second value of a tick: ignored
        tick(&mut app, None);
        tick(&mut app, None);
        tick(&mut app, Some(7.0));

        let series = app.session.history.get(KEY).expect("the series");
        let (skip, shown, _) = series.tail_stats(16);
        let values: Vec<f64> = (0..shown).map(|i| series.tail_value(skip, i)).collect();
        // Without the two zeros 6 and 7 would be neighbours, and every
        // sample before the gap two ticks out of place on the time axis.
        assert_eq!(values, [5.0, 6.0, 0.0, 0.0, 7.0]);
    }

    #[test]
    fn the_cursor_does_not_follow_a_row_key_to_another_process() {
        let proc_row = |pid: i32, name: &str, power_w: f32| ProcessPower {
            pid,
            ppid: 1,
            group_root_pid: pid,
            group_root_name: name.into(),
            name: name.into(),
            power_w,
            energy_mj: 1000.0 * power_w as f64,
            alive: true,
            ..Default::default()
        };
        let metrics = |procs: Vec<ProcessPower>| {
            let mut m = bare_machine();
            m.all_procs_power_w = procs.iter().map(|p| p.power_w).sum();
            m.top_processes = procs;
            m
        };
        let first = proc_row(100, "first", 5.0);
        let last = proc_row(700, "last", 1.0);
        let with_a = metrics(vec![
            first.clone(),
            proc_row(500, "selected", 3.0),
            last.clone(),
        ]);

        let mut app = App::new(250);
        app.grouped = false;
        app.update(with_a.clone());
        app.update(with_a);
        render_screen(&mut app, 136, 40);
        select_row(&mut app, "selected");
        let key_of_selected = app.session.proc_key_of(500).expect("a row key");
        assert_eq!(app.cursor_key, Some(key_of_selected));

        // Between two builds of the tree the selected process exits, and a
        // new one is given its row key. (With a redraw every 2 to 8 samples
        // the tree used to be built that rarely.)
        let gone = metrics(vec![first.clone(), last.clone()]);
        app.session
            .ingest(&gone, &mut app.sma, &app.pinned, &mut app.collapsed);
        let with_b = metrics(vec![proc_row(600, "newcomer", 9.0), first, last]);
        app.session
            .ingest(&with_b, &mut app.sma, &app.pinned, &mut app.collapsed);
        assert_eq!(
            app.session.proc_key_of(600),
            Some(key_of_selected),
            "the scenario needs the key to be recycled"
        );
        app.metrics = with_b;
        app.rebuild_visible_rows(false);

        let under_cursor = app.row_pids_cache[app.cursor];
        assert_ne!(
            under_cursor,
            Some(600),
            "the cursor jumped onto a process the user never selected: {:#?}",
            app.row_labels_cache
        );
    }

    /// A child that sleeps until it is signalled; killed and reaped on drop.
    struct Sleeper(std::process::Child);

    impl Sleeper {
        fn spawn() -> Self {
            let child = Command::new("/bin/sleep")
                .arg("600")
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn /bin/sleep");
            Self(child)
        }

        fn pid(&self) -> i32 {
            self.0.id() as i32
        }

        fn is_running(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// An app whose only process row is `pid`, started at `start_abstime`,
    /// with the cursor on that row.
    fn app_with_process_selected(pid: i32, start_abstime: u64) -> App {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
        m.all_procs_power_w = 0.5;
        m.all_procs_energy_mj = 100.0;
        m.top_processes = vec![ProcessPower {
            pid,
            ppid: 1,
            group_root_pid: pid,
            group_root_name: "sleep".into(),
            name: "sleep".into(),
            power_w: 0.5,
            energy_mj: 100.0,
            start_abstime,
            alive: true,
            ..Default::default()
        }];
        let mut app = App::new(250);
        app.update(m.clone());
        m.all_procs_energy_mj = 200.0;
        m.top_processes[0].energy_mj = 200.0;
        app.update(m);
        render_screen(&mut app, 136, 40);
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(
            app.row_pids_cache.get(app.cursor).copied().flatten(),
            Some(pid),
            "the cursor is on the process row"
        );
        app
    }

    fn press(app: &mut App, ch: char) {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    fn toast_text(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    #[test]
    fn x_then_y_terminates_the_selected_process() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = Sleeper::spawn();
        let pid = child.pid();
        let started = crate::process_utils::process_start_abstime(pid).unwrap();
        let mut app = app_with_process_selected(pid, started);

        press(&mut app, 'x');
        assert!(app.confirm_kill.is_some(), "x asks first");
        assert!(child.is_running());
        press(&mut app, 'y');
        assert!(
            toast_text(&app).starts_with("Sent SIGTERM"),
            "{}",
            toast_text(&app)
        );
        assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn y_does_not_signal_a_process_that_took_over_the_pid() {
        // The row is a process that had this pid before: same pid, another
        // start time. Whatever has the pid now must not get the signal.
        let mut child = Sleeper::spawn();
        let pid = child.pid();
        let started = crate::process_utils::process_start_abstime(pid).unwrap();
        let mut app = app_with_process_selected(pid, started - 1);

        press(&mut app, 'x');
        press(&mut app, 'y');
        assert!(
            toast_text(&app).contains("already exited"),
            "{}",
            toast_text(&app)
        );
        assert!(child.is_running(), "an unrelated process was signalled");
    }

    #[test]
    fn any_other_key_cancels_the_kill_prompt_and_pause_refuses_it() {
        let mut child = Sleeper::spawn();
        let pid = child.pid();
        let started = crate::process_utils::process_start_abstime(pid).unwrap();
        let mut app = app_with_process_selected(pid, started);

        // (`y` is not pressed without a prompt in these tests: it is then the
        // report key, and would overwrite the clipboard of whoever runs them.)
        press(&mut app, 'x');
        press(&mut app, 'n');
        assert!(app.confirm_kill.is_none());
        assert!(child.is_running());

        // Paused, the list is a picture of the past: no prompt is offered.
        press(&mut app, 'p');
        press(&mut app, 'x');
        assert!(app.confirm_kill.is_none());
        assert!(
            toast_text(&app).starts_with("Paused"),
            "{}",
            toast_text(&app)
        );
        assert!(child.is_running());
    }

    /// The screen after `m` was ingested twice (totals need two samples; the
    /// second is `later`, `m` with its session totals moved on) with every
    /// subtree expanded.
    fn expanded_screen(m: &Metrics, later: &Metrics) -> Vec<String> {
        let mut app = App::new(250);
        app.update(m.clone());
        app.update(later.clone());
        press(&mut app, '+');
        render_screen(&mut app, 136, 110)
    }

    fn line_with<'a>(lines: &'a [String], needle: &str) -> &'a str {
        lines
            .iter()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?} in:\n{}", lines.join("\n")))
    }

    /// A machine with a live SoC and system rail, nothing else attached.
    fn bare_machine() -> Metrics {
        let mut m = Metrics::default();
        m.sys_power_w = 20.0;
        m.soc.ecpu_clusters = vec![CpuCluster {
            name: "E".into(),
            total_w: 2.0,
            cores: vec![CpuCore {
                name: "ECPU0".into(),
                watts: 1.5,
            }],
        }];
        m.soc.cpu_w = 2.0;
        m.soc.gpu_w = 1.0;
        m.soc.compute_total();
        m
    }

    #[test]
    fn a_sensor_that_reads_zero_is_still_the_measured_one() {
        // The backlight is off: the rail reads 0 W. The Mac has the rail, so
        // the row stays measured and keeps the rail's session energy; it must
        // not switch to the brightness model and that model's energy.
        let mut m = bare_machine();
        m.display.available = true;
        m.display.estimated_power_w = 3.0;
        m.backlight_power_w = 0.0;
        m.smc.backlight = true;
        let mut later = m.clone();
        later.cumulative.backlight_wh = 0.004;
        later.cumulative.display_est_wh = 0.050;
        let lines = expanded_screen(&m, &later);
        let row = line_with(&lines, "Backlight");
        assert!(
            row.contains(" 0.000 W") && row.contains("4.00 mWh"),
            "{row}"
        );
        assert!(!row.contains('≈'), "{row}");

        // A Mac without the rail shows the model, marked as such.
        m.smc.backlight = false;
        later.smc.backlight = false;
        let lines = expanded_screen(&m, &later);
        let row = line_with(&lines, "Display");
        assert!(
            row.contains("≈3.000 W") && row.contains("≈50.00 mWh"),
            "{row}"
        );
    }

    #[test]
    fn declared_usb_maximum_is_not_taken_out_of_the_system_power() {
        // Nothing measures the port: 500 mA is what the device may draw.
        let mut m = bare_machine();
        let rest_without = {
            let lines = expanded_screen(&m, &m);
            line_with(&lines, "Rest of System").to_string()
        };
        m.usb_devices = vec![UsbDevice {
            name: "Stick".into(),
            power_ma: Some(500),
            location_id: 0x0110_0000,
            ..Default::default()
        }];
        let lines = expanded_screen(&m, &m);
        assert!(line_with(&lines, "USB (1 device)").contains("≤2.500 W"));
        assert_eq!(
            line_with(&lines, "Rest of System"),
            rest_without,
            "an upper bound was subtracted from the measured system power"
        );
        // 20 W system − 3 W SoC: all of the rest is still unaccounted.
        assert!(rest_without.contains("≈17.000 W"), "{rest_without}");

        // A port that reports what it sources is a measurement and counts.
        m.usb_power_per_port = vec![UsbPortPower {
            port_index: 1,
            power_w: 1.25,
            sourcing: true,
            location_id: 0x0110_0000,
        }];
        m.usb_power_out_w = 1.25;
        let lines = expanded_screen(&m, &m);
        assert!(line_with(&lines, "USB (1 device)").contains(" 1.250 W"));
        assert!(line_with(&lines, "Rest of System").contains("≈15.750 W"));
    }

    #[test]
    fn a_soc_without_any_source_is_not_shown_as_pending() {
        let mut m = Metrics::default();
        m.sys_power_w = 20.0;
        let lines = expanded_screen(&m, &m);
        assert!(
            line_with(&lines, "SoC").contains("pending…"),
            "no sample yet"
        );

        // IOReport does not exist here (a virtual machine): never pending.
        m.soc.cpu_unavailable = true;
        m.soc.rails_unavailable = true;
        let lines = expanded_screen(&m, &m);
        let row = line_with(&lines, "SoC");
        assert!(row.contains("n/a") && !row.contains("pending"), "{row}");
        assert!(!row.contains("0.000 W"), "{row}");
    }

    #[test]
    fn cpu_power_without_a_source_reads_na_not_zero_watts() {
        let mut m = bare_machine();
        m.soc.cpu_w = 0.0;
        m.soc.ecpu_clusters[0].total_w = 0.0;
        m.soc.ecpu_clusters[0].cores[0].watts = 0.0;
        m.soc.compute_total();
        m.soc.cpu_unavailable = true;
        m.soc.cores_estimated = true;
        m.soc.clusters_estimated = true;
        m.cpu_usage_pct = vec![40.0];
        m.cpu_high_tier = vec![false];
        let lines = expanded_screen(&m, &m);
        for needle in ["CPU (1 cores", "E-Cores (1 cores", "ECPU0"] {
            let row = line_with(&lines, needle);
            assert!(row.contains("n/a"), "{row}");
            assert!(!row.contains("0.000 W"), "0 W nobody measured: {row}");
        }
        // The GPU, which is measured, is unaffected.
        assert!(line_with(&lines, "GPU (").contains(" 1.000 W"));
    }

    #[test]
    fn vrm_loss_is_not_shown_while_soc_rails_are_missing() {
        let mut m = bare_machine();
        m.smc_rails.vrm_input_w = 8.0;
        m.smc_rails.soc_vrm_w = 8.0;
        m.temperatures = vec![TempSensor {
            key: "TVMR".into(),
            category: "VRM".into(),
            value_celsius: 50.0,
            stale: false,
        }];
        let lines = expanded_screen(&m, &m);
        let row = line_with(&lines, "VRM / PMIC");
        assert!(row.contains("38% eff") && row.contains(" 5.000 W"), "{row}");

        // CPU + GPU only: 8 W in minus 3 W known is not 5 W of heat.
        m.soc.rails_unavailable = true;
        let lines = expanded_screen(&m, &m);
        let row = line_with(&lines, "VRM / PMIC");
        assert!(row.contains("loss n/a") && row.contains("n/a"), "{row}");
        assert!(!row.contains("eff") && !row.contains(" W"), "{row}");
        assert!(line_with(&lines, "SoC Buck VRM").contains("n/a"));
    }

    #[test]
    fn vrm_stage_energies_add_up_to_the_loss_and_are_estimates() {
        let mut m = bare_machine();
        m.smc_rails.vrm_input_w = 8.0;
        m.smc_rails.soc_vrm_w = 6.0;
        m.smc_rails.pmic_master_w = 2.0;
        let mut later = m.clone();
        // 80 mWh in, 30 mWh of it reached the SoC: 50 mWh lost, three
        // quarters of the input through the buck stage.
        later.cumulative.vrm_input_wh = 0.080;
        later.cumulative.vrm_soc_wh = 0.030;
        later.cumulative.vrm_psvr_wh = 0.060;
        later.cumulative.vrm_ppmc_wh = 0.020;
        let lines = expanded_screen(&m, &later);
        assert!(line_with(&lines, "VRM / PMIC").contains("50.00 mWh"));
        let buck = line_with(&lines, "SoC Buck VRM");
        let pmic = line_with(&lines, "Primary PMIC");
        assert!(
            buck.contains("≈37.50 mWh") && buck.contains("≈3.750 W"),
            "{buck}"
        );
        assert!(
            pmic.contains("≈12.50 mWh") && pmic.contains("≈1.250 W"),
            "{pmic}"
        );
    }

    #[test]
    fn fan_rows_follow_what_the_smc_has() {
        let fan = |id: u32, measured: Option<f32>| FanInfo {
            id,
            name: format!("Fan {id}"),
            actual_rpm: 2000.0,
            min_rpm: 1000.0,
            max_rpm: 6000.0,
            estimated_power_w: 0.10,
            smc_power_w: measured,
        };
        // Not read yet: pending.
        let mut m = bare_machine();
        let lines = expanded_screen(&m, &m);
        assert!(line_with(&lines, "Fans").contains("pending…"));

        // Read, and there are none (a fanless Mac): no row at all.
        m.smc.sampled = true;
        let lines = expanded_screen(&m, &m);
        assert!(!lines.iter().any(|l| l.contains("Fans")), "{lines:#?}");

        // One fan measured, one modelled: the sum is an estimate.
        m.fans = vec![fan(0, Some(0.20)), fan(1, None)];
        let lines = expanded_screen(&m, &m);
        assert!(line_with(&lines, "Fans").contains("≈0.300 W"));
        // Both measured: exact.
        m.fans = vec![fan(0, Some(0.20)), fan(1, Some(0.25))];
        let lines = expanded_screen(&m, &m);
        let row = line_with(&lines, "Fans");
        assert!(row.contains(" 0.450 W") && !row.contains('≈'), "{row}");
    }

    #[test]
    fn a_fan_keeps_its_session_energy_when_another_is_missing_from_a_sample() {
        // Fan 0 failed to read: the list holds fan 1 only, in first place.
        let mut m = bare_machine();
        m.smc.sampled = true;
        m.fans = vec![FanInfo {
            id: 1,
            name: "Fan 1".into(),
            actual_rpm: 2000.0,
            max_rpm: 6000.0,
            estimated_power_w: 0.10,
            ..Default::default()
        }];
        let mut later = m.clone();
        later.cumulative.per_fan_wh = vec![0.007, 0.003];
        let lines = expanded_screen(&m, &later);
        let row = line_with(&lines, "Fan 1 (");
        assert!(
            row.contains("≈3.00 mWh"),
            "fan 1 shows its own total: {row}"
        );
    }

    /// A MacBook whose gauge reads `drain_w` (positive: leaving the battery).
    fn battery_metrics(external: bool, drain_w: f64) -> Metrics {
        let mut m = Metrics::default();
        m.sys_power_w = 30.0;
        m.battery.present = true;
        m.battery.max_capacity = 100;
        m.battery.percent = 80.0;
        m.battery.external_connected = external;
        m.battery.drain_w = drain_w;
        m.adapter.connected = external;
        m
    }

    /// The battery row and the battery line of the report after two samples,
    /// the second of which has moved the session totals.
    fn battery_row_and_report(mut m: Metrics) -> (String, String) {
        let mut app = App::new(250);
        app.update(m.clone());
        m.cumulative.battery_drained_wh = 0.002;
        m.cumulative.battery_charged_wh = 0.005;
        app.update(m);
        let row = render_screen(&mut app, 136, 40)
            .into_iter()
            .find(|l| l.contains("Battery ("))
            .expect("a battery row");
        let report = app
            .format_session_report()
            .lines()
            .find(|l| l.starts_with("- Battery"))
            .expect("a battery line in the report")
            .to_string();
        (row, report)
    }

    #[test]
    fn battery_discharging_on_its_adapter_is_shown_as_a_drain() {
        // A charger weaker than the load: adapter attached, power leaving.
        let (row, report) = battery_row_and_report(battery_metrics(true, 12.0));
        assert!(row.contains("discharging on power"), "{row}");
        assert!(row.contains("-12.000 W"), "{row}");
        assert!(
            row.contains("-2.00 mWh"),
            "drained energy, not charged: {row}"
        );
        assert!(report.contains("(-12.00 W"), "{report}");
    }

    #[test]
    fn battery_charging_is_shown_as_positive_whatever_the_adapter_flag_says() {
        for external in [true, false] {
            let (row, report) = battery_row_and_report(battery_metrics(external, -20.0));
            assert!(row.contains(" 20.000 W"), "{row}");
            assert!(!row.contains("-20.000 W"), "{row}");
            assert!(row.contains("5.00 mWh") && !row.contains("-5.00"), "{row}");
            assert!(report.contains("(20.00 W"), "{report}");
        }
        let (row, _) = battery_row_and_report(battery_metrics(true, -20.0));
        assert!(row.contains("charging…"), "{row}");
        // Nothing flowing on the adapter is neither.
        let (row, _) = battery_row_and_report(battery_metrics(true, 0.0));
        assert!(
            row.contains("on power") && !row.contains("discharging"),
            "{row}"
        );
    }

    #[test]
    fn battery_row_on_battery_follows_the_system_rail_as_an_estimate() {
        // The gauge still holds a minute-old 11 W; the system draws 30 W.
        let mut m = battery_metrics(false, 11.0);
        m.smc.system = true;
        let (row, report) = battery_row_and_report(m);
        assert!(row.contains("≈-30.000 W"), "{row}");
        assert!(row.contains("-2.00 mWh"), "energy stays the gauge's: {row}");
        assert!(report.contains("(≈-30.00 W"), "{report}");

        // Without a system rail the gauge is all there is, and it is exact.
        let (row, report) = battery_row_and_report(battery_metrics(false, 11.0));
        assert!(row.contains("-11.000 W") && !row.contains('≈'), "{row}");
        assert!(report.contains("(-11.00 W"), "{report}");
    }
}
