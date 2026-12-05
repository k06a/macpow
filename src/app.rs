use crate::ui::format::*;
use crate::ui::render::{
    draw_charts, draw_footer, draw_help_overlay, draw_tree_buf, FooterPrompt, HeaderBadges,
};
use crate::ui::state::{
    active_process_slice_source, soc_core_watts, total_usb_watts, MetricsSma, ProcessSlice,
    SessionState, SoftwareMode,
};
use crate::ui::tree::{build_visible_rows, ViewConfig};
use macpow::metrics::SamplerOptions;
use macpow::types::*;
use ratatui::crossterm;
use ratatui::layout::Rect;
use ratatui::Frame;
use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

const DOUBLE_CLICK_MAX: Duration = Duration::from_millis(450);
const TOAST_DURATION: Duration = Duration::from_millis(2500);

pub struct App {
    pub metrics: Metrics,
    pending_metrics: Option<Metrics>,
    pub cursor: usize,
    cursor_key: Option<&'static str>,
    pub session: SessionState,
    sma: MetricsSma,
    pub sma_window: u32,
    pub sw_mode: SoftwareMode,
    pub proc_slice: ProcessSlice,
    pub grouped: bool,
    pub quiet: bool,
    pub paused: bool,
    pub show_help: bool,
    pub filter_editing: bool,
    pub filter_query: String,
    confirm_kill: Option<(i32, String)>,
    toast: Option<(String, Instant)>,
    pub interval_ms: u64,
    sampling_interval_ms: u64,
    pub pinned: Vec<&'static str>,
    pub collapsed: HashSet<&'static str>,
    pub total_rows: usize,
    row_keys_cache: Vec<Option<&'static str>>,
    row_chart_keys_cache: Vec<Option<&'static str>>,
    row_parents_cache: Vec<Option<&'static str>>,
    row_pids_cache: Vec<Option<i32>>,
    row_labels_cache: Vec<String>,
    row_has_children: Vec<bool>,
    row_toggle_end_x: Vec<u16>,
    pub row_is_sep: Vec<bool>,
    pub machine_name: String,
    tree_data_y: u16,
    tree_scroll: usize,
    tree_vis_h: usize,
    term_height: u16,
    last_click: Option<(usize, Instant)>,
    dirty: bool,
}

impl App {
    pub const SAMPLER_OPTIONS: SamplerOptions = SamplerOptions {
        uncategorized_temps: false,
        wifi_ssid: false,
        full_power_assertions: false,
    };

    pub fn new(interval_ms: u64) -> Self {
        let machine_name = read_machine_name();
        Self {
            metrics: Metrics::default(),
            pending_metrics: None,
            cursor: 1,
            cursor_key: Some("system"),
            session: SessionState::new(),
            sma: MetricsSma::new(0.0),
            sma_window: 0,
            sw_mode: SoftwareMode::default(),
            proc_slice: ProcessSlice::default(),
            grouped: true,
            quiet: false,
            paused: false,
            show_help: false,
            filter_editing: false,
            filter_query: String::new(),
            confirm_kill: None,
            toast: None,
            interval_ms,
            sampling_interval_ms: interval_ms,
            pinned: Vec::new(),
            collapsed: [
                "wifi",
                "bluetooth",
                "ssd",
                "ecpu",
                "pcpu",
                "gpu",
                "ane",
                "display",
                "fabric",
                "usb0",
                "usb1",
                "usb2",
                "usb3",
                "usb4",
                "usb5",
                "usb6",
                "usb7",
                "ethernet",
                "ssd_nand",
                "trackpad",
            ]
            .into_iter()
            .collect(),
            total_rows: 0,
            row_keys_cache: Vec::new(),
            row_chart_keys_cache: Vec::new(),
            row_parents_cache: Vec::new(),
            row_pids_cache: Vec::new(),
            row_labels_cache: Vec::new(),
            row_has_children: Vec::new(),
            row_toggle_end_x: Vec::new(),
            row_is_sep: Vec::new(),
            machine_name,
            tree_data_y: 0,
            tree_scroll: 0,
            tree_vis_h: 0,
            term_height: 40,
            last_click: None,
            dirty: true,
        }
    }

    pub fn mark_dirty(&mut self) {
        if !self.paused || self.toast.is_some() {
            self.dirty = true;
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        if let Some((_, since)) = &self.toast {
            if since.elapsed() >= TOAST_DURATION {
                self.toast = None;
                self.dirty = true;
            }
        }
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
        }

        if self.show_help {
            match key.code {
                KeyCode::Esc | KeyCode::F(1) | KeyCode::Enter => {
                    self.show_help = false;
                    self.dirty = true;
                }
                KeyCode::Char(ch)
                    if matches!(normalize_shortcut_char(ch), 'q' | '?') || ch == '?' =>
                {
                    self.show_help = false;
                    self.dirty = true;
                }
                _ => {}
            }
            return false;
        }

        if let Some((pid, name)) = self.confirm_kill.take() {
            if let KeyCode::Char(ch) = key.code {
                if normalize_shortcut_char(ch) == 'y' {
                    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
                    if rc == 0 {
                        self.set_toast(format!("Sent SIGTERM to {name} (pid {pid})"));
                    } else {
                        self.set_toast(format!("Could not signal pid {pid} (permission denied)"));
                    }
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
                }
                KeyCode::Esc => {
                    self.filter_editing = false;
                    self.filter_query.clear();
                    self.dirty = true;
                }
                KeyCode::Backspace => {
                    self.filter_query.pop();
                    self.dirty = true;
                }
                KeyCode::Char(ch) if !ch.is_control() => {
                    self.filter_query.push(ch);
                    self.dirty = true;
                }
                _ => {}
            }
            return false;
        }

        if let KeyCode::Char(ch) = key.code {
            if ch == '?' {
                self.show_help = true;
                self.dirty = true;
                return false;
            }
            if ch == '/' {
                self.filter_editing = true;
                self.dirty = true;
                return false;
            }
            let norm = normalize_shortcut_char(ch);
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
                    self.dirty = true;
                }
                'l' => {
                    self.expand_or_child();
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
                    self.sw_mode = self.sw_mode.next();
                    self.dirty = true;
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
            KeyCode::F(1) => {
                self.show_help = !self.show_help;
                self.dirty = true;
            }
            KeyCode::Esc => {
                if !self.filter_query.is_empty() {
                    self.filter_query.clear();
                    self.dirty = true;
                } else {
                    return true;
                }
            }
            KeyCode::Tab => {
                self.sw_mode = self.sw_mode.next();
                self.dirty = true;
            }
            KeyCode::BackTab => {
                self.sw_mode = self.sw_mode.prev();
                self.dirty = true;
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
                self.dirty = true;
            }
            KeyCode::Right | KeyCode::Enter => {
                self.expand_or_child();
                self.dirty = true;
            }
            KeyCode::Home => {
                self.cursor = cursor_target(&self.row_is_sep, 0, 0);
                self.sync_cursor_key();
                self.dirty = true;
            }
            KeyCode::End => {
                let last = self.row_is_sep.len().saturating_sub(1);
                self.cursor = cursor_target(&self.row_is_sep, last, 0);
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

    fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if !self.paused {
            if let Some(m) = self.pending_metrics.take() {
                self.ingest(m);
            }
        }
    }

    fn prompt_kill_selected(&mut self) {
        let Some(Some(pid)) = self.row_pids_cache.get(self.cursor).copied() else {
            self.set_toast("Select a single live process row to send SIGTERM");
            return;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            self.set_toast("Refusing to signal macpow or init");
            return;
        }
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
        self.confirm_kill = Some((pid, short_name));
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
        let soc_w = soc_core_watts(&m.soc);
        let soc_wh = self.session.wh_diff(c.cpu_wh, b.cpu_wh)
            + self.session.wh_diff(c.gpu_wh, b.gpu_wh)
            + self.session.wh_diff(c.ane_wh, b.ane_wh)
            + self.session.wh_diff(c.dram_wh, b.dram_wh)
            + self.session.wh_diff(c.gpu_sram_wh, b.gpu_sram_wh)
            + self.session.wh_diff(c.isp_wh, b.isp_wh)
            + self.session.wh_diff(c.media_wh, b.media_wh)
            + self.session.wh_diff(c.fabric_wh, b.fabric_wh);
        let disp_w = (if m.backlight_power_w > 0.0 {
            s.backlight.get()
        } else {
            s.display.get()
        }) + s.display_soc.get()
            + s.display_ext.get();
        let disp_wh = (if m.backlight_power_w > 0.0 {
            self.session.wh_diff(c.backlight_wh, b.backlight_wh)
        } else {
            self.session.wh_diff(c.display_est_wh, b.display_est_wh)
        }) + self.session.wh_diff(c.display_soc_wh, b.display_soc_wh)
            + self.session.wh_diff(c.display_ext_wh, b.display_ext_wh);
        let ssd_w = s.ssd.get();
        let ssd_wh = self.session.wh_diff(c.ssd_wh, b.ssd_wh);
        let (usb_w, _) = total_usb_watts(m);
        let periph_w = s.wifi.get() + s.bluetooth.get() + s.pcie.get() + usb_w;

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
            out.push_str(&format!(
                "- Battery: {:.0}% ({:.2} W, health {:.1}%, {} cycles)\n",
                m.battery.percent, m.battery.drain_w, m.battery.health_pct, m.battery.cycle_count
            ));
        }
        out.push_str(&format!(
            "- System Total: {:.3} W ({})\n",
            sys_w,
            fmt_wh(sys_wh).trim()
        ));
        out.push_str(&format!(
            "  - SoC: {:.3} W ({}) [CPU {:.2} W, GPU {:.2} W, ANE {:.2} W, DRAM {:.2} W]\n",
            soc_w,
            fmt_wh(soc_wh).trim(),
            s.cpu.get(),
            s.gpu.get(),
            s.ane.get(),
            s.dram.get()
        ));
        out.push_str(&format!(
            "  - Display: {:.3} W ({})\n",
            disp_w,
            fmt_wh(disp_wh).trim()
        ));
        out.push_str(&format!(
            "  - SSD: {:.3} W ({})\n",
            ssd_w,
            fmt_wh(ssd_wh).trim()
        ));
        out.push_str(&format!("  - Peripherals: {:.3} W\n", periph_w));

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
                out.push_str(&format!(
                    "  - {} (pid {}): {}, {}, RAM {}\n",
                    strip_control_chars(&p.name),
                    p.pid,
                    fmt_adaptive_power(p.power_w).trim(),
                    fmt_wh(adj_mj / 3600.0 / 1000.0).trim(),
                    human_bytes(p.phys_mem_bytes as f64)
                ));
            }
        }
        out
    }

    fn yank_session_report(&mut self) {
        let report = self.format_session_report();
        let ok = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut child| {
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(report.as_bytes())?;
                }
                child.wait()
            })
            .is_ok_and(|s| s.success());
        if ok {
            self.set_toast("Copied session report to clipboard");
        } else {
            self.set_toast("Clipboard copy unavailable");
        }
    }

    fn move_cursor(&mut self, delta: i32) {
        self.cursor = cursor_target(&self.row_is_sep, self.cursor, delta);
        self.sync_cursor_key();
    }

    fn sync_cursor_key(&mut self) {
        if let Some(Some(k)) = self.row_keys_cache.get(self.cursor) {
            self.cursor_key = Some(*k);
        }
    }

    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        if self.show_help {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.show_help = false;
                self.dirty = true;
            }
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let y = mouse.row;
                if y >= self.tree_data_y {
                    let vi = (y - self.tree_data_y) as usize;
                    if vi < self.tree_vis_h {
                        let target = self.tree_scroll + vi;
                        if target < self.total_rows
                            && !self.row_is_sep.get(target).copied().unwrap_or(false)
                        {
                            let now = Instant::now();
                            let has_kids =
                                self.row_has_children.get(target).copied().unwrap_or(false);
                            let toggle_x = self.row_toggle_end_x.get(target).copied().unwrap_or(0);
                            let on_disclosure = has_kids && mouse.column <= toggle_x;
                            let is_double_click = self.last_click.is_some_and(|(prev_row, t)| {
                                prev_row == target && now.duration_since(t) <= DOUBLE_CLICK_MAX
                            });

                            self.cursor = target;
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
                self.move_cursor(-3);
                self.dirty = true;
            }
            MouseEventKind::ScrollDown => {
                self.move_cursor(3);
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
        if let Some(key) = target_key {
            if let Some(pos) = self.pinned.iter().position(|&k| k == key) {
                self.pinned.remove(pos);
            } else {
                self.pinned.push(key);
            }
        }
    }

    fn collapse_or_parent(&mut self) {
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
                self.sync_cursor_key();
            }
        }
    }

    fn expand_or_child(&mut self) {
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
        self.collapsed.clear();
    }

    fn reset(&mut self) {
        self.session.reset(&self.metrics, &mut self.sma);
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
            if !self.pinned.contains(&ck) && self.session.history.contains_key(ck) {
                keys.push(ck);
            }
        }
        for &pk in self.pinned.iter().rev() {
            keys.push(pk);
        }
        keys
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        self.term_height = area.height;

        let view_cfg = ViewConfig {
            sw_mode: self.sw_mode,
            proc_slice: self.proc_slice,
            grouped: self.grouped,
            quiet: self.quiet,
            filter: &self.filter_query,
            machine_name: &self.machine_name,
            term_height: self.term_height,
        };
        let rows = build_visible_rows(
            &self.metrics,
            &self.sma,
            &mut self.session,
            &mut self.collapsed,
            &self.pinned,
            &view_cfg,
        );

        self.total_rows = rows.len();

        let prev_key = self
            .row_keys_cache
            .get(self.cursor)
            .copied()
            .flatten()
            .or(self.cursor_key);
        self.row_keys_cache = rows.iter().map(|r| r.key).collect();
        self.row_chart_keys_cache = rows.iter().map(|r| r.chart_key.or(r.key)).collect();
        self.row_parents_cache = rows.iter().map(|r| r.parent).collect();
        self.row_pids_cache = rows.iter().map(|r| r.pid).collect();
        self.row_labels_cache = rows.iter().map(|r| r.label.clone()).collect();
        self.row_has_children = rows.iter().map(|r| r.has_children).collect();
        self.row_is_sep = rows.iter().map(|r| r.is_sep).collect();

        if let Some(pk) = prev_key {
            if let Some(pos) = self.row_keys_cache.iter().position(|k| *k == Some(pk)) {
                self.cursor = pos;
            }
        }
        self.cursor = cursor_target(
            &self.row_is_sep,
            self.cursor.min(self.total_rows.saturating_sub(1)),
            0,
        );
        self.sync_cursor_key();

        for r in &rows {
            if let Some(key) = r.key {
                if !r.label.is_empty()
                    && self.session.labels.get(key).map(String::as_str) != Some(r.label.as_str())
                {
                    self.session
                        .labels
                        .insert(key, strip_control_chars(&r.label));
                }
            }
        }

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
        let max_slots = (max_chart_h / CHART_HEIGHT) as usize;
        let chart_slots = if max_slots == 0 {
            0
        } else {
            chart_keys.len().min(max_slots)
        };
        let chart_h = chart_slots as u16 * CHART_HEIGHT;

        let footer_h = area.height.min(1);
        let chart_h = chart_h.min(area.height.saturating_sub(footer_h));
        let tree_h = area.height.saturating_sub(chart_h + footer_h);

        let tree_area = Rect::new(area.x, area.y, area.width, tree_h);
        let chart_area = Rect::new(area.x, area.y + tree_h, area.width, chart_h);
        let footer_area = Rect::new(area.x, area.y + tree_h + chart_h, area.width, footer_h);

        let badges = HeaderBadges {
            paused: self.paused,
            quiet: self.quiet,
            filter: &self.filter_query,
            thermal: self.metrics.thermal_pressure,
        };
        let vp = draw_tree_buf(
            f,
            tree_area,
            &rows,
            self.cursor,
            &self.collapsed,
            &self.session,
            &badges,
        );
        self.tree_data_y = vp.data_y;
        self.tree_scroll = vp.scroll;
        self.tree_vis_h = vp.vis_h;
        self.row_toggle_end_x = rows
            .iter()
            .map(|r| vp.tree_x + r.prefix.width() as u16 + 2)
            .collect();

        if chart_h > 0 {
            draw_charts(f, chart_area, &chart_keys, &self.pinned, &self.session);
        }

        let prompt = if self.filter_editing {
            FooterPrompt::FilterInput {
                query: &self.filter_query,
            }
        } else if let Some((pid, ref name)) = self.confirm_kill {
            FooterPrompt::ConfirmKill { pid, name }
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

        if self.show_help {
            draw_help_overlay(f, area);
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
        macpow::topology::sysctl_string(name)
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
    use crate::ui::state::{proc_key, soc_core_watts, usb_key};
    use crate::ui::temp_map::{group_sensor_suffixes, selected_cpu_core_temps, suffix_to_base62};
    use crate::ui::tree::{split_usage_by_tier, tier_label};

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
        app.machine_name = "Test Mac".into();
        app.update(m);
        app.pinned = vec![proc_key(&mut app.session.proc_keys, 4242), usb_key(0)];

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
            " evil]52;c;AAAA[2J (pid 4242) — 0.500 W [pinned]",
            " Stick]52;c;AAAA[2J (1.5Mbps) — 0.000 W [pinned]",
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
        let lines = render_screen(&mut app, 110, 40);

        assert!(lines
            .iter()
            .any(|l| l.contains("Mem") && l.contains("Power")));
        assert!(lines
            .iter()
            .any(|l| l.contains("DRAM (128 GB)") && l.contains("82.3 GB")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Software · Power (top") && l.contains("82/128 GB")));
        assert!(lines
            .iter()
            .any(|l| l.contains("live-worker (pid 101)") && l.contains("512.0 MB")));
        let dead_line = lines
            .iter()
            .find(|l| l.contains("exited-worker (pid 202) [dead]"))
            .expect("dead process row rendered");
        assert!(
            !dead_line.contains("256.0 MB"),
            "exited process must not claim live RAM: {dead_line}"
        );
    }

    #[test]
    fn software_modes_cycle_power_disk_network_and_wakeups_with_inspector() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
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
            energy_mj: 3600.0 * 1000.0,
            alive: true,
            phys_mem_bytes: 64 * 1024 * 1024,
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
        let lines = render_screen(&mut app, 125, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("Software · Power") && l.contains("1.500 W")));
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let lines = render_screen(&mut app, 125, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("sync-daemon (pid 777) [no-sleep] — 1.500 W")));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Lock: DisplaySleep") && l.contains("Disk 20.0 MB/s")),
            "multi-axis Inspector should appear on chart bottom border"
        );

        // 2. Tab -> Disk I/O
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Disk);
        let lines = render_screen(&mut app, 125, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("Software · Disk I/O") && l.contains("20.0 MB/s")));

        // 3. 'ь' -> Network
        app.handle_key(KeyEvent::new(KeyCode::Char('ь'), KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Network);
        let lines = render_screen(&mut app, 125, 45);
        assert!(lines
            .iter()
            .any(|l| l.contains("Software · Network") && l.contains("4.0 MB/s")));

        // 4. Tab -> Wakeups
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.sw_mode, SoftwareMode::Wakeups);
        let lines = render_screen(&mut app, 125, 45);
        assert!(lines.iter().any(|l| l.contains("Software · Wakeups")
            && l.contains("240.0 /s")
            && l.contains("4.8k")));
    }

    #[test]
    fn app_grouping_folds_helper_processes_and_g_toggles_flat_pids() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut m = Metrics::default();
        m.top_processes.push(ProcessPower {
            pid: 500,
            name: "Cursor".into(),
            power_w: 0.6,
            energy_mj: 2000.0,
            alive: true,
            phys_mem_bytes: 512 * 1024 * 1024,
            ..Default::default()
        });
        m.top_processes.push(ProcessPower {
            pid: 501,
            name: "Cursor Helper (Renderer)".into(),
            power_w: 0.9,
            energy_mj: 3000.0,
            alive: true,
            phys_mem_bytes: 1536 * 1024 * 1024,
            ..Default::default()
        });

        let mut app = App::new(250);
        app.update(m);

        let lines = render_screen(&mut app, 120, 40);
        assert!(lines.iter().any(|l| l.contains("Cursor (2 procs)")
            && l.contains("2.00 GB")
            && l.contains("1.500 W")));
        assert!(!lines.iter().any(|l| l.contains("Cursor Helper (Renderer)")));

        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert!(!app.grouped);
        let lines = render_screen(&mut app, 120, 40);
        assert!(lines.iter().any(|l| l.contains("Cursor (pid 500)")));
        assert!(lines
            .iter()
            .any(|l| l.contains("Cursor Helper (Renderer) (pid 501)")));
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
        assert!(lines
            .iter()
            .any(|l| l.contains("Controls & Epistemic Legend")));
        assert!(!app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!app.show_help);

        let report = app.format_session_report();
        assert!(report.contains("# macpow Session Report — M5 Max Test"));
        assert!(report.contains("System Total:"));
    }
}
