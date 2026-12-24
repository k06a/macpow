use macpow::app::App;
use macpow::diagnostics::{self, write_smc_entries};
use macpow::metrics::{Sampler, SamplerOptions};
use macpow::types::Metrics;

use anyhow::Result;
use clap::Parser;
use ratatui::backend::{Backend, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{self, DisableMouseCapture, Event, KeyEventKind};
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::crossterm::ExecutableCommand;
use ratatui::layout::{Position, Size};
use ratatui::Terminal;
use std::ffi::OsString;
use std::io::{self, stdout, Write};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Accepted `--interval` values, in milliseconds. The sources do not change
/// faster than every 100 ms, so anything lower only repeats the same numbers
/// (unlimited, `--json --interval 0` wrote about 190 MB/s of duplicates). The
/// lower bound is the Sampler's own floor, so the two cannot disagree. The
/// upper bound keeps a typo from looking like a hung program.
const INTERVAL_MS: std::ops::RangeInclusive<u64> = macpow::metrics::MIN_INTERVAL_MS..=60_000;

#[derive(Parser, Debug)]
#[command(
    name = env!("CARGO_PKG_NAME"),
    version,
    about = "Apple Silicon Power Monitor TUI",
    // Written out: clap is built without its `usage` feature, and left
    // the line empty.
    override_usage = "macpow [OPTIONS]\n       macpow run -- <COMMAND>...",
    args_conflicts_with_subcommands = true
)]
struct CliArgs {
    /// Sampling interval in milliseconds (100 to 60000)
    #[arg(long, default_value_t = 250, value_parser = clap::value_parser!(u64).range(INTERVAL_MS))]
    interval: u64,

    /// Output JSON Lines to stdout instead of the TUI: one compact object per
    /// line, one line per interval
    #[arg(long)]
    json: bool,

    /// With --json: stop after this many lines (default: until interrupted)
    #[arg(long, value_name = "N", requires = "json", value_parser = clap::value_parser!(u64).range(1..))]
    count: Option<u64>,

    /// Send no DNS queries. The Net tab then names remote hosts only from
    /// /etc/hosts, ~/.ssh/config and a built-in table of well-known networks,
    /// and shows the others by address
    #[arg(long)]
    no_dns: bool,

    /// Dump all IOReport channel names and exit (for diagnostics)
    #[arg(long)]
    dump: bool,

    /// Dump every SMC key (name, type, decoded value, raw bytes) and exit.
    /// Output mirrors `iSMC raw` format for cross-reference. The bytes of
    /// keys that identify this Mac, or are not known not to, are printed as
    /// `xx`
    #[arg(long)]
    dump_smc: bool,

    /// With --dump-smc: print the bytes of every key. Not for publishing
    #[arg(long, requires = "dump_smc")]
    unredacted: bool,

    /// Write an anonymous report on this Mac, made to be published, to
    /// DIR/<model>-<chip>-macOS-<version>/ (what --dump and --dump-smc print)
    /// and exit. DIR is the current directory if left out
    #[arg(long, value_name = "DIR", num_args = 0..=1, default_missing_value = ".")]
    report: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Subcommand>,
}

#[derive(clap::Subcommand, Debug)]
enum Subcommand {
    /// Run a command and report the energy it and its child processes used
    #[command(override_usage = "macpow run -- <COMMAND>...")]
    Run {
        /// The command and its arguments
        #[arg(
            required = true,
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "COMMAND"
        )]
        command: Vec<OsString>,
    },
}

fn main() -> Result<()> {
    let args = CliArgs::parse();

    if let Some(Subcommand::Run { command }) = args.command {
        return run_command(command);
    }

    if args.dump {
        // An error, not just a message: a script that collects diagnostics
        // must be able to tell a failed dump from a successful one.
        let ior = macpow::ioreport::IOReportSampler::new().map_err(|e| {
            anyhow::anyhow!(
                "Failed to initialize IOReport: {e}\n\
                 This Mac may not support the required IOReport channels."
            )
        })?;
        return dump_result(dump_ioreport(&ior), "IOReport: no channels to dump");
    }

    if args.dump_smc {
        return run_dump_smc(args.unredacted);
    }

    if let Some(dir) = args.report {
        return run_report(&dir);
    }

    if args.json {
        run_json(args.interval, args.count)
    } else {
        run_tui(args.interval, !args.no_dns)
    }
}

// Timing model, the same for both front ends.
//
// The Sampler runs one thread per data source. Each thread re-reads its source
// every `--interval` and publishes the result into shared state (Bluetooth
// batteries, per-process network counters and the Wi-Fi SSID fallback start a
// subprocess, so they refresh no more often than every 10 s, 2 s and 30 s), and
// `Sampler::snapshot` copies that state without waiting for any of them. The
// front end owns the Sampler and takes a snapshot at the moment it is about to
// use one, so it always shows the newest published state, never a queued one:
//
// - `--json` prints one snapshot every `--interval`;
// - the TUI ingests one snapshot every `--interval` (keeping SMA and sparkline
//   history at uniform sampling cadence) and redraws the screen every refresh
//   interval (`i` stretches redraws to 2x, 4x and 8x) or on user input.

/// Starts the sampler threads; they run until the process exits.
///
/// The Sampler is never dropped on purpose. Its `Drop` joins every source
/// thread, and each of them may be asleep for a whole interval, so quitting
/// would hang for up to `--interval` (measured: 0.96 s at 1000 ms). The threads
/// hold nothing that has to be released before the process ends.
fn start_sampler(interval_ms: u64, options: SamplerOptions) -> ManuallyDrop<Sampler> {
    ManuallyDrop::new(Sampler::with_options(interval_ms, options))
}

fn run_json(interval_ms: u64, count: Option<u64>) -> Result<()> {
    // No SIGINT handler on purpose: JSON mode has nothing to clean up, so the
    // default disposition (die at once, even while blocked on a slow reader)
    // is what we want. A handler that calls `process::exit` is not
    // async-signal-safe: it aborts when it interrupts a write to stdout.
    // Everything the sampler can read that the JSON carries: it lists every
    // sensor, but not the per-host breakdown of process traffic
    // (`net_endpoints` is not serialised), and working that out is what sends
    // DNS lookups. A stream of numbers into a pipe should not do that.
    let sampler = start_sampler(
        interval_ms,
        SamplerOptions {
            process_net_endpoints: false,
            ..SamplerOptions::default()
        },
    );
    let mut out = stdout().lock();
    let mut left = count;
    // (`Some(0)` cannot be asked for: `--count` starts at 1.)
    while left != Some(0) {
        std::thread::sleep(Duration::from_millis(interval_ms));
        if let Err(e) = write_json_line(&mut out, &sampler.snapshot()) {
            // A reader that has seen enough and closed the pipe
            // (`macpow --json | head -1`) is a normal way to stop.
            return match e.kind() {
                io::ErrorKind::BrokenPipe => Ok(()),
                _ => Err(e.into()),
            };
        }
        left = left.map(|n| n - 1);
    }
    Ok(())
}

/// Writes one snapshot as a single line of compact JSON (JSON Lines) and
/// flushes it, so a reader gets every object as soon as it exists.
fn write_json_line(out: &mut impl Write, m: &Metrics) -> io::Result<()> {
    // Serialise into memory first: the whole line then reaches stdout in one
    // write instead of dribbling through std's 1 KB line buffer.
    let mut line = serde_json::to_vec(m)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// Gives the terminal back to the shell. Every step is tried and none of them
/// reports a failure: the terminal may be gone, and then there is nobody to
/// report to.
fn restore_terminal() {
    // ratatui hides the cursor while it draws.
    let _ = stdout().execute(Show);
    let _ = stdout().execute(DisableMouseCapture);
    let _ = disable_raw_mode();
    let _ = stdout().execute(LeaveAlternateScreen);
}

/// The terminal in TUI mode: raw input, alternate screen, mouse reporting.
/// Dropping it gives the terminal back, so every way out of `run_tui` (quit
/// key, signal, `?` on an error) leaves a usable shell.
struct TuiMode;

impl TuiMode {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        // Raw mode is on: from here an early return has to undo it.
        let mode = TuiMode;
        stdout().execute(EnterAlternateScreen)?;
        // Enable button clicks + wheel (?1000h), button-held drag for chart
        // border resizing (?1002h), and SGR extended coordinates (?1006h),
        // omitting ?1003h (any-event motion) so unpressed mouse hover never
        // floods stdin with 120–240 events/s.
        {
            let mut out = stdout();
            out.write_all(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h")?;
            out.flush()?;
        }
        Ok(mode)
    }
}

impl Drop for TuiMode {
    fn drop(&mut self) {
        // While unwinding, the panic hook has already restored the terminal
        // and the message is on the normal screen. Leaving the alternate
        // screen a second time would move the cursor back on top of it.
        if !std::thread::panicking() {
            restore_terminal();
        }
    }
}

/// Makes a panic of the UI thread readable: the terminal is given back first,
/// then the previous hook prints. Printed while the alternate screen is up,
/// the message would disappear together with that screen.
fn install_panic_hook() {
    let ui_thread = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A sampler thread can panic as well, and the TUI keeps running then.
        // Only a panic on the UI thread ends it.
        if std::thread::current().id() == ui_thread {
            restore_terminal();
        }
        previous(info);
    }));
}

/// Set when the process is asked to stop: by the signal handler, or by the TUI
/// loop itself when its terminal goes away. The loop polls it and leaves
/// through its normal exit, which restores the terminal.
static TERMINATE: AtomicBool = AtomicBool::new(false);

/// How long the TUI waits for input before it looks at `TERMINATE` again. A
/// signal ends the wait only if it arrives while the wait is in progress: one
/// that arrives just before it starts would go unnoticed for the whole wait,
/// and crossterm restarts its own poll when a signal interrupts it.
const SIGNAL_CHECK: Duration = Duration::from_millis(100);

extern "C" fn request_terminate(_signal: libc::c_int) {
    TERMINATE.store(true, Ordering::Relaxed);
}

/// Routes SIGINT, SIGTERM and SIGHUP to `TERMINATE`. Their default action
/// kills the process on the spot and leaves the shell in raw mode, on the
/// alternate screen and with mouse reporting on.
fn install_terminate_handlers() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `request_terminate` has the signature signal(2) expects and
        // only stores to an atomic, which is async-signal-safe.
        unsafe {
            libc::signal(signal, request_terminate as *const () as libc::sighandler_t);
        }
    }
}

/// What the terminal had for the TUI at the end of a wait.
#[derive(Debug, PartialEq, Eq)]
enum TerminalInput {
    /// There are bytes to read.
    Ready,
    /// Nothing to read: the timeout passed, or a signal cut the wait short.
    Quiet,
    /// The terminal is gone: nothing will ever be read from it again.
    Gone,
}

/// Waits up to `timeout` for input on the terminal open as `fd`.
///
/// The TUI does this wait itself and only hands crossterm a terminal that is
/// still there. crossterm does not survive one that goes away: reading it
/// returns end of file from then on, and the read loop of crossterm's event
/// source (`UnixInternalEventSource::try_read`) leaves only with an event or
/// with "would block". It never returns, so `event::poll` outlives its timeout,
/// `TERMINATE` is never looked at again, and the orphaned process keeps one
/// core busy until it is killed.
///
/// A terminal goes away in two ways, and poll(2) reports both (measured on
/// macOS 27):
///
/// * its window is closed or the connection drops (the pty master closes):
///   `POLLHUP`;
/// * the shell dies while the terminal emulator lives on (the kernel revokes
///   the terminal of a session that lost its leader): `POLLNVAL`.
fn wait_for_terminal(fd: libc::c_int, timeout: Duration) -> io::Result<TerminalInput> {
    let mut poll_fd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // Rounded up: a wait that ends before its deadline is repeated with 0 ms
    // and spins until the deadline arrives.
    let timeout_ms = timeout.as_nanos().div_ceil(1_000_000);
    let mut timeout_ms = libc::c_int::try_from(timeout_ms).unwrap_or(libc::c_int::MAX);
    loop {
        // SAFETY: `poll_fd` is one valid `pollfd`, and 1 is the count passed.
        if unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) } >= 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        // A signal cut the wait short. The waiting is over, the caller has a
        // flag to look at, but the answer must still come from the terminal:
        // the SIGHUP of a terminal that goes away arrives before poll reports
        // it gone, and "nothing to read" would send the caller to crossterm.
        timeout_ms = 0;
    }
    if poll_fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return Ok(TerminalInput::Gone);
    }
    if poll_fd.revents & libc::POLLIN != 0 {
        let mut avail: libc::c_int = 0;
        // On macOS XNU PTYs, `ptmx_close` can wake `poll(POLLIN)` at EOF a few
        // microseconds before `POLLHUP` is visible (`POLLIN` set with 0 readable
        // bytes). Detect EOF via `FIONREAD == 0` so crossterm never spins on `read() == 0`.
        // SAFETY: `FIONREAD` writes one `int`, and `avail` is one.
        if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) } == 0 && avail == 0 {
            return Ok(TerminalInput::Gone);
        }
        return Ok(TerminalInput::Ready);
    }
    Ok(TerminalInput::Quiet)
}

/// The descriptor crossterm reads the keyboard from, if the TUI can watch it:
/// stdin, when it is a terminal that poll(2) can wait on.
///
/// crossterm reads stdin only when it is a terminal and opens the controlling
/// terminal itself otherwise, and poll(2) reports `/dev/tty` (`macpow
/// </dev/tty`) as invalid from the start. In both cases there is nothing to
/// watch and the waiting stays with crossterm, which on macOS fails to set up
/// its reader for either: the TUI then ends at once with that error.
fn watched_keyboard() -> Option<libc::c_int> {
    // SAFETY: isatty only inspects the descriptor.
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return None;
    }
    match wait_for_terminal(libc::STDIN_FILENO, Duration::ZERO) {
        Ok(TerminalInput::Ready | TerminalInput::Quiet) => Some(libc::STDIN_FILENO),
        Ok(TerminalInput::Gone) => {
            // Terminal closed while samplers were starting: mark TERMINATE so
            // we exit cleanly instead of falling through to crossterm on a dead PTY!
            TERMINATE.store(true, Ordering::Relaxed);
            Some(libc::STDIN_FILENO)
        }
        Err(_) => None,
    }
}

/// Waits for terminal input until `deadline`. Returns `None` when the deadline
/// passes first, a termination signal arrives or the terminal goes away;
/// `TERMINATE` is set in the last two cases.
///
/// `keyboard` is what [`watched_keyboard`] found when the TUI started. Asking
/// again here would be asking a terminal that may be gone by now, and one that
/// is gone no longer counts as a terminal.
fn next_event(
    deadline: Instant,
    keyboard: Option<libc::c_int>,
    has_buffered: &mut bool,
) -> io::Result<Option<Event>> {
    let mut wait = Duration::ZERO;
    loop {
        match keyboard {
            Some(fd) => {
                let state = wait_for_terminal(fd, wait)?;
                if state == TerminalInput::Gone {
                    TERMINATE.store(true, Ordering::Relaxed);
                }
                if TERMINATE.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                if state == TerminalInput::Ready || *has_buffered {
                    if event::poll(Duration::ZERO)? {
                        *has_buffered = true;
                        return event::read().map(Some);
                    }
                    *has_buffered = false;
                }
            }
            None => {
                if event::poll(wait)? {
                    return event::read().map(Some);
                }
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || TERMINATE.load(Ordering::Relaxed) {
            return Ok(None);
        }
        wait = left.min(SIGNAL_CHECK);
    }
}

/// Drains any additional events already buffered inside crossterm's parser
/// (or newly queued on `keyboard`) immediately after `next_event` read one
/// event, checking `wait_for_terminal` before each poll so a sudden hangup
/// never reaches crossterm.
fn poll_buffered_or_ready_event(
    keyboard: Option<libc::c_int>,
    has_buffered: &mut bool,
) -> io::Result<Option<Event>> {
    if let Some(fd) = keyboard {
        let state = wait_for_terminal(fd, Duration::ZERO)?;
        if state == TerminalInput::Gone {
            TERMINATE.store(true, Ordering::Relaxed);
            *has_buffered = false;
            return Ok(None);
        }
        if TERMINATE.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if state != TerminalInput::Ready && !*has_buffered {
            return Ok(None);
        }
    }
    if event::poll(Duration::ZERO)? {
        *has_buffered = true;
        return event::read().map(Some);
    }
    *has_buffered = false;
    Ok(None)
}

/// Buffered TTY backend wrapping `CrosstermBackend<BufWriter<Stdout>>`:
/// 1. Accumulates each full frame inside a 256 KB user-space buffer wrapped in
///    DEC Mode 2026 synchronized update sequences (`\x1b[?2026h`..`\x1b[?2026l`),
///    collapsing ~200 per-cell `write(1, ...)` syscalls into a single flush.
/// 2. Queries window dimensions via `ioctl(STDOUT_FILENO, TIOCGWINSZ)` directly
///    on fd 1 instead of `crossterm::terminal::size()`, avoiding `open("/dev/tty")`
///    `devfs` vnode lock stalls on macOS.
struct FastTtyBackend<W: Write = io::BufWriter<io::Stdout>> {
    inner: CrosstermBackend<W>,
}

impl FastTtyBackend<io::BufWriter<io::Stdout>> {
    fn new() -> Self {
        Self {
            inner: CrosstermBackend::new(io::BufWriter::with_capacity(256 * 1024, stdout())),
        }
    }
}

impl<W: Write> Backend for FastTtyBackend<W> {
    type Error = io::Error;

    fn clear_region(&mut self, clear_type: ratatui::backend::ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.write_all(b"\x1b[?2026h")?;
        self.inner.draw(content)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn size(&self) -> io::Result<Size> {
        match stdout_winsize() {
            Some(ws) => Ok(Size::new(ws.ws_col, ws.ws_row)),
            None => self.inner.size(),
        }
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        match stdout_winsize() {
            Some(ws) => Ok(WindowSize {
                columns_rows: Size::new(ws.ws_col, ws.ws_row),
                pixels: Size::new(ws.ws_xpixel, ws.ws_ypixel),
            }),
            None => self.inner.window_size(),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.write_all(b"\x1b[?2026l")?;
        Backend::flush(&mut self.inner)
    }
}

/// The size of the terminal on stdout, from one `ioctl`; `None` if stdout is
/// not a terminal or reports no rows or columns.
fn stdout_winsize() -> Option<libc::winsize> {
    // SAFETY: `winsize` is four `u16`; all zeros is a valid value of it.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `TIOCGWINSZ` writes one `winsize`, and `ws` is one.
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    (ok && ws.ws_col > 0 && ws.ws_row > 0).then_some(ws)
}

fn run_tui(interval_ms: u64, dns_lookups: bool) -> Result<()> {
    // SAFETY: `isatty` only looks at the descriptor number it is given.
    if unsafe { libc::isatty(libc::STDOUT_FILENO) } == 0 {
        anyhow::bail!("TUI requires a real terminal. Use --json for piped output.");
    }
    // Before the terminal is touched, so that there is no moment in which a
    // signal still kills the process with the terminal in TUI mode.
    install_terminate_handlers();
    let _tui_mode = TuiMode::enter()?;
    install_panic_hook();

    // Never dropped on purpose. All its `Drop` does is show the cursor again,
    // which `restore_terminal` does as well, and it reports a failure with
    // `eprintln!`: that panics when stderr is a terminal that has gone away,
    // and the TUI would end with a panic instead of ending quietly.
    let mut terminal = ManuallyDrop::new(Terminal::new(FastTtyBackend::new())?);
    let mut app = App::new(interval_ms);
    // Show the still empty screen before starting the sampler: its start-up
    // reads take several hundred milliseconds.
    let _ = app.take_dirty();
    terminal.draw(|f| app.draw(f))?;
    let sampler = start_sampler(
        interval_ms,
        SamplerOptions {
            dns_lookups,
            ..App::SAMPLER_OPTIONS
        },
    );
    let keyboard = watched_keyboard();
    let sample_period = Duration::from_millis(interval_ms);
    // Quick initial snapshot shortly after startup so sources that read
    // immediately (Battery, SMC, Display, Keyboard, Memory, WiFi) appear
    // without waiting a full `--interval`.
    // Cap interactive redraws at 125 FPS (8 ms — ProMotion 120 Hz VSync) with
    // 0 ms latency on the first input after idle, coalescing 250–500 Hz MacBook
    // trackpad inertia wheel bursts so terminal emulators never build a backlog.
    const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(8);
    let mut last_draw_at = Instant::now() - MIN_FRAME_INTERVAL;
    let mut has_buffered_input = false;
    let mut next_sample = Instant::now() + Duration::from_millis(50).min(sample_period);
    let mut next_draw = next_sample;

    while !TERMINATE.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_sample {
            app.ingest(sampler.snapshot());
            next_sample = now + sample_period;
        }
        if now >= next_draw {
            app.mark_dirty();
            next_draw = now + app.refresh_interval();
        }
        let earliest_frame = last_draw_at + MIN_FRAME_INTERVAL;
        let deadline = if app.peek_dirty() {
            if now >= earliest_frame {
                let _ = app.take_dirty();
                terminal.draw(|f| app.draw(f))?;
                last_draw_at = Instant::now();
                next_sample.min(next_draw)
            } else {
                earliest_frame.min(next_sample).min(next_draw)
            }
        } else {
            next_sample.min(next_draw)
        };
        if let Some(first_ev) = next_event(deadline, keyboard, &mut has_buffered_input)? {
            let mut should_quit = false;
            let apply_ev = |ev: Event, app: &mut App| -> bool {
                match ev {
                    Event::Key(key) if key.kind == KeyEventKind::Press && app.handle_key(key) => {
                        return true;
                    }
                    Event::Mouse(mouse) => app.handle_mouse(mouse),
                    Event::Resize(_, _) => app.on_resize(),
                    _ => {}
                }
                false
            };
            should_quit |= apply_ev(first_ev, &mut app);
            // Coalesce bursts of queued terminal events (120–300 Hz trackpad scrolls,
            // mouse chart-border drags, held arrow keys, multi-event reads) into a single redraw!
            for _ in 0..256 {
                if should_quit {
                    break;
                }
                let Some(ev) = poll_buffered_or_ready_event(keyboard, &mut has_buffered_input)?
                else {
                    break;
                };
                should_quit |= apply_ev(ev, &mut app);
            }
            if should_quit {
                break;
            }
        }
    }
    Ok(())
}

/// Prints the IOReport channels, unless an identifier of this Mac is among
/// them (none is known to be).
fn dump_ioreport(ior: &macpow::ioreport::IOReportSampler) -> Result<usize> {
    let mut text = Vec::new();
    let written = ior.write_channels(&mut text)?;
    diagnostics::ensure_anonymous("the dump", &text, &diagnostics::machine_identifiers())?;
    let mut out = stdout().lock();
    out.write_all(&text)?;
    out.flush()?;
    Ok(written)
}

/// Dump every SMC key in the same format as `iSMC raw`, so the output can be
/// diffed against existing dumps in `dkorunic/iSMC/reports/`.
///
/// The output is made to be published, so the keys that identify this Mac or
/// may do so are printed without their bytes (`macpow::diagnostics`), unless
/// `unredacted` asks for all of it.
fn run_dump_smc(unredacted: bool) -> Result<()> {
    let mut smc =
        macpow::smc::SmcConnection::open().map_err(|e| anyhow::anyhow!("SMC open failed: {e}"))?;
    let mut entries = smc.dump_all();
    let blanked = if unredacted {
        diagnostics::Blanked::default()
    } else {
        diagnostics::redact(&mut entries, &diagnostics::machine_identifiers())
    };
    let mut out = io::BufWriter::new(stdout().lock());
    let written = write_smc_entries(&mut out, &entries).map_err(Into::into);
    drop(out);
    if !blanked.is_empty() {
        // (Not `eprintln!`: it panics when stderr is closed.)
        let _ = writeln!(
            io::stderr(),
            "macpow: some bytes are left out: {} (--unredacted prints them)",
            blanked.summary()
        );
    }
    dump_result(
        written,
        "SMC: no keys returned (the kernel may have refused the enumeration)",
    )
}

/// `--report DIR`: writes both dumps into the directory of this Mac inside
/// `dir`. The path of that directory is all that goes to stdout, so that a
/// script can take it from there.
fn run_report(dir: &Path) -> Result<()> {
    let report = diagnostics::write_report(dir)?;
    println!("{}", report.dir.display());
    let blanked = if report.blanked.is_empty() {
        "none had to be blanked".to_string()
    } else {
        format!("blanked: {}", report.blanked.summary())
    };
    let searched = if report.identifiers.is_empty() {
        "This Mac's own identifiers could not be read, so the files were not searched for them: \
         look through them before you publish them."
            .to_string()
    } else {
        format!(
            "Searched both files for identifiers of this Mac ({}): none found.",
            report.identifiers.join(", ")
        )
    };
    let _ = writeln!(
        io::stderr(),
        "macpow: wrote ioreport.txt ({} channels) and smc.txt ({} keys; {blanked}).\n\
         {searched}\n\
         To share it, attach both files to an issue or add the directory to dumps/ in a pull \
         request: https://github.com/k06a/macpow",
        report.channels,
        report.smc_keys
    );
    Ok(())
}

/// `macpow run -- <command>`: runs the command with the terminal it was
/// given, prints what it used to stderr when it ends, and exits with its
/// exit status (see `macpow::run`).
fn run_command(command: Vec<OsString>) -> Result<()> {
    use macpow::process_utils::try_wait_child;
    use macpow::run::{Exit, RunReport, TreeMeter};
    use macpow::types::SourceState;

    // The shortest period there is: a process is seen at the scans only.
    let scan_period = Duration::from_millis(macpow::metrics::MIN_INTERVAL_MS);
    // What stays after leaving out everything a run has no use for.
    let sampler = start_sampler(
        scan_period.as_millis() as u64,
        SamplerOptions {
            uncategorized_temps: false,
            wifi_ssid: false,
            full_power_assertions: false,
            process_net_endpoints: false,
            dns_lookups: false,
            temperatures: false,
            process_net_counters: false,
            process_windows: false,
            peripherals: false,
        },
    );
    // The command starts once the processes have been scanned for the first
    // time (a process counts from its birth only if it is born after a
    // scan) and the power sources that the attribution divides have their
    // first readings. A source that never answers does not hold it up.
    let ready_by = Instant::now() + Duration::from_secs(3);
    loop {
        let m = sampler.snapshot();
        let scanned = !m.process_candidates.is_empty();
        let measured = m.sources.soc != SourceState::Pending
            && m.sources.sys_power_w != SourceState::Pending
            && !m.cpu_usage_pct.is_empty();
        if (scanned && measured) || Instant::now() >= ready_by {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let shown: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let mut shown = shown.join(" ");
    if shown.chars().count() > 60 {
        shown = shown.chars().take(59).chain(['…']).collect();
    }

    let before = sampler.snapshot();
    let started = Instant::now();
    let child = match std::process::Command::new(&command[0])
        .args(&command[1..])
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            let _ = writeln!(io::stderr(), "macpow: cannot run {shown}: {e}");
            // What a shell exits with for a command it cannot start.
            std::process::exit(if e.kind() == io::ErrorKind::NotFound {
                127
            } else {
                126
            });
        }
    };
    // Ctrl-C and Ctrl-\ go to the command, which shares the terminal; this
    // process has to outlive it to report. Set after the spawn: an ignored
    // signal would stay ignored in the command.
    for signal in [libc::SIGINT, libc::SIGQUIT] {
        // SAFETY: `SIG_IGN` is a valid disposition for signal(2).
        unsafe {
            libc::signal(signal, libc::SIG_IGN);
        }
    }

    let pid = child.id();
    let mut meter = TreeMeter::new(pid as i32);
    let mut observed = None;
    let mut observe = |meter: &mut TreeMeter| {
        let processes = sampler.processes();
        // Nothing new unless the process thread has published a new list.
        if !observed
            .as_ref()
            .is_some_and(|last| std::sync::Arc::ptr_eq(last, &processes))
        {
            meter.observe(&processes);
            observed = Some(processes);
        }
    };
    let exit = loop {
        // (Reaped here, and so never through `child`.)
        if let Some(exit) = try_wait_child(pid)? {
            break exit;
        }
        observe(&mut meter);
        std::thread::sleep(Duration::from_millis(5));
    };
    let wall = started.elapsed();
    observe(&mut meter);
    let after = sampler.snapshot();

    // The SMC thread adds to the system's energy once per scan period, so
    // the difference is that much off at either end: too much for a run of
    // a few periods.
    let machine_mj = (after.sources.sys_power_w == SourceState::Ok && wall >= 10 * scan_period)
        .then_some((after.cumulative.sys_wh - before.cumulative.sys_wh) * 3_600_000.0);
    let tier = |index: usize, fallback: &str| {
        after
            .cpu_tier_names
            .get(index)
            .cloned()
            .unwrap_or_else(|| fallback.into())
    };
    let report = RunReport {
        command: shown,
        wall,
        exit: match (exit.code, exit.signal) {
            (Some(code), _) => Exit::Code(code),
            (None, signal) => Exit::Signal(signal.unwrap_or(0)),
        },
        seen: meter.usage(),
        processes: meter.processes(),
        cpu_time: exit.cpu_time,
        machine_mj,
        tier_names: [tier(0, "Efficiency"), tier(1, "Performance")],
        scan_period,
    };
    let _ = io::stderr().write_all(report.render().as_bytes());
    std::process::exit(report.exit.status());
}

/// How a `--dump` or `--dump-smc` run ends, given how many entries were
/// written.
///
/// * A reader that closed the pipe before the end (`macpow --dump | head`)
///   is a normal way to stop, as it is for `--json`. (`println!` panics on
///   such a pipe, which is why the dumps are written with `writeln!`.)
/// * A dump without a single entry is a failure, with `empty` as its
///   message: a script collecting diagnostics must not take an empty file
///   for a dump.
fn dump_result(written: Result<usize>, empty: &str) -> Result<()> {
    match written {
        Ok(0) => Err(anyhow::anyhow!("{empty}")),
        Ok(_) => Ok(()),
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// A writer whose reader has gone away.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn smc_entry(key: &str, data_type: &str, payload: &[u8]) -> macpow::smc::RawSmcEntry {
        let mut bytes = [0u8; 32];
        bytes[..payload.len()].copy_from_slice(payload);
        macpow::smc::RawSmcEntry {
            key: key.into(),
            data_type: data_type.into(),
            data_size: payload.len() as u32,
            bytes,
            redacted: false,
        }
    }

    #[test]
    fn smc_dump_writes_one_line_per_key() {
        let entries = [
            smc_entry("B0CT", "ui16", &[0xf1, 0x00]),
            // A type the dump cannot decode is listed by its bytes alone.
            smc_entry("zzzz", "ch8*", &[0x41, 0x42]),
        ];
        let mut out = Vec::new();
        assert_eq!(write_smc_entries(&mut out, &entries).unwrap(), 2);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "  B0CT  [ui16]  241 (bytes f1 00)\n  zzzz  [ch8*]  (bytes 41 42)\n"
        );
    }

    #[test]
    fn a_dump_whose_reader_has_closed_the_pipe_ends_normally() {
        // `macpow --dump-smc | head -1`: `println!` panicked here (exit 101).
        let entries = [smc_entry("B0CT", "ui16", &[0xf1, 0x00])];
        let written = write_smc_entries(&mut ClosedPipe, &entries);
        assert_eq!(
            written.as_ref().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(dump_result(written.map_err(Into::into), "empty").is_ok());
    }

    #[test]
    fn an_empty_dump_and_any_other_error_are_failures() {
        // Nothing written: not a dump, whatever the exit of the writes.
        let empty = write_smc_entries(&mut Vec::new(), &[]).map_err(Into::into);
        let error = dump_result(empty, "SMC: no keys returned").unwrap_err();
        assert_eq!(error.to_string(), "SMC: no keys returned");
        // Only a closed pipe is a normal end.
        let denied: io::Error = io::ErrorKind::PermissionDenied.into();
        assert!(dump_result(Err(denied.into()), "empty").is_err());
        assert!(dump_result(Err(anyhow::anyhow!("sampling failed")), "empty").is_err());
        assert!(dump_result(Ok(1), "empty").is_ok());
    }

    /// A pseudo-terminal: the terminal emulator's end, then the end a program
    /// reads its keyboard from.
    fn pseudo_terminal() -> (OwnedFd, OwnedFd) {
        let (mut emulator, mut keyboard) = (0, 0);
        // SAFETY: openpty(3) stores two new descriptors in the out-parameters
        // and accepts null for the name, the termios and the window size.
        let rc = unsafe {
            libc::openpty(
                &mut emulator,
                &mut keyboard,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        // SAFETY: both descriptors were just created and have no other owner.
        unsafe {
            (
                OwnedFd::from_raw_fd(emulator),
                OwnedFd::from_raw_fd(keyboard),
            )
        }
    }

    fn terminal_input(keyboard: &OwnedFd, timeout: Duration) -> TerminalInput {
        wait_for_terminal(keyboard.as_raw_fd(), timeout).unwrap()
    }

    #[test]
    fn terminal_wait_tells_input_from_silence() {
        let (emulator, keyboard) = pseudo_terminal();
        assert_eq!(
            terminal_input(&keyboard, Duration::ZERO),
            TerminalInput::Quiet
        );

        // A whole line: a terminal that is not in raw mode hands over nothing less.
        File::from(emulator.try_clone().unwrap())
            .write_all(b"q\n")
            .unwrap();
        assert_eq!(
            terminal_input(&keyboard, Duration::from_secs(60)),
            TerminalInput::Ready
        );
    }

    #[test]
    fn terminal_wait_does_not_end_before_its_timeout() {
        let (_emulator, keyboard) = pseudo_terminal();
        // 1.5 ms cut down to poll's whole milliseconds would be a wait of 1 ms.
        let timeout = Duration::from_micros(1500);
        let started = Instant::now();
        assert_eq!(terminal_input(&keyboard, timeout), TerminalInput::Quiet);
        assert!(started.elapsed() >= timeout, "{:?}", started.elapsed());
    }

    #[test]
    fn terminal_wait_reports_a_closed_terminal_as_gone() {
        let (emulator, keyboard) = pseudo_terminal();
        drop(emulator);
        // At once, whatever the timeout, and every time it is asked.
        for timeout in [Duration::ZERO, Duration::from_secs(60)] {
            assert_eq!(terminal_input(&keyboard, timeout), TerminalInput::Gone);
        }
    }

    fn parse_interval(value: &str) -> Result<u64, clap::Error> {
        CliArgs::try_parse_from(["macpow", "--interval", value]).map(|args| args.interval)
    }

    #[test]
    fn interval_defaults_to_250_and_accepts_100_ms_to_one_minute() {
        assert_eq!(CliArgs::try_parse_from(["macpow"]).unwrap().interval, 250);
        assert_eq!(parse_interval("100").unwrap(), 100);
        assert_eq!(parse_interval("60000").unwrap(), 60_000);
    }

    #[test]
    fn interval_outside_the_range_is_a_usage_error() {
        for value in ["0", "1", "99", "60001", "18446744073709551615"] {
            let err = parse_interval(value).unwrap_err();
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::ValueValidation,
                "--interval {value}"
            );
        }
    }

    #[test]
    fn i_key_steps_through_multiples_of_the_sampling_interval() {
        let mut steps = vec![250];
        for _ in 0..4 {
            steps.push(App::next_refresh_ms(250, steps[steps.len() - 1]));
        }
        assert_eq!(steps, [250, 500, 1000, 2000, 250]);

        // A custom --interval is the base of the cycle and is never undercut.
        assert_eq!(App::next_refresh_ms(300, 300), 600);
        assert_eq!(App::next_refresh_ms(300, 2400), 300);
        assert_eq!(App::next_refresh_ms(60_000, 480_000), 60_000);
    }

    #[test]
    fn json_line_is_one_compact_object_per_line() {
        let mut out = Vec::new();
        write_json_line(&mut out, &Metrics::default()).unwrap();
        write_json_line(&mut out, &Metrics::default()).unwrap();

        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n'));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one line per object");
        for line in lines {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(value.is_object());
        }
    }

    #[test]
    fn json_line_reports_a_closed_pipe_as_broken_pipe() {
        let err = write_json_line(&mut ClosedPipe, &Metrics::default()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn fast_tty_backend_wraps_frames_in_dec_2026_sync_sequences() {
        use ratatui::style::{Color, Modifier, Style};
        use std::cell::RefCell;
        use std::rc::Rc;

        struct SharedVec(Rc<RefCell<Vec<u8>>>);
        impl Write for SharedVec {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let captured = Rc::new(RefCell::new(Vec::<u8>::new()));
        let mut backend = FastTtyBackend {
            inner: CrosstermBackend::new(SharedVec(Rc::clone(&captured))),
        };
        backend.hide_cursor().unwrap();
        backend.clear().unwrap();
        backend.set_cursor_position(Position::new(0, 0)).unwrap();

        let mut cell = Cell::default();
        cell.set_symbol("≈").set_style(
            Style::default()
                .fg(Color::Rgb(80, 220, 120))
                .add_modifier(Modifier::BOLD),
        );
        backend.draw(std::iter::once((0u16, 0u16, &cell))).unwrap();
        Backend::flush(&mut backend).unwrap();
        backend.show_cursor().unwrap();

        let raw = captured.borrow();
        let out = String::from_utf8_lossy(&raw);
        assert!(out.contains("\x1b[?2026h"), "must open DEC 2026 sync frame");
        assert!(
            out.contains("\x1b[?2026l"),
            "must close DEC 2026 sync frame"
        );
        assert!(out.contains('≈'), "must emit UTF-8 glyph payload");
    }
}
