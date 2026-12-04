mod app;
mod ui;

use macpow::metrics::{Sampler, SamplerOptions};
use macpow::types::Metrics;

use anyhow::Result;
use app::App;
use clap::Parser;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::crossterm::ExecutableCommand;
use ratatui::Terminal;
use std::io::{self, stdout, Write};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Accepted `--interval` values, in milliseconds. The sources do not change
/// faster than every 100 ms, so anything lower only repeats the same numbers
/// (unlimited, `--json --interval 0` wrote about 190 MB/s of duplicates). The
/// lower bound is the Sampler's own floor, so the two cannot disagree. The
/// upper bound keeps a typo from looking like a hung program.
const INTERVAL_MS: std::ops::RangeInclusive<u64> = macpow::metrics::MIN_INTERVAL_MS..=60_000;

#[derive(Parser, Debug)]
#[command(name = env!("CARGO_PKG_NAME"), version, about = "Apple Silicon Power Monitor TUI")]
struct CliArgs {
    /// Sampling interval in milliseconds (100 to 60000)
    #[arg(long, default_value_t = 250, value_parser = clap::value_parser!(u64).range(INTERVAL_MS))]
    interval: u64,

    /// Output JSON Lines to stdout instead of the TUI: one compact object per
    /// line, one line per interval
    #[arg(long)]
    json: bool,

    /// Dump all IOReport channel names and exit (for diagnostics)
    #[arg(long)]
    dump: bool,

    /// Dump every SMC key (name, type, decoded value, raw bytes) and exit.
    /// Output mirrors `iSMC raw` format for cross-reference. Useful for triaging
    /// power readings on new hardware (see GitHub issue #12).
    #[arg(long)]
    dump_smc: bool,
}

fn main() -> Result<()> {
    let args = CliArgs::parse();

    if args.dump {
        // An error, not just a message: a script that collects diagnostics
        // must be able to tell a failed dump from a successful one.
        let ior = macpow::ioreport::IOReportSampler::new().map_err(|e| {
            anyhow::anyhow!(
                "Failed to initialize IOReport: {e}\n\
                 This Mac may not support the required IOReport channels."
            )
        })?;
        ior.dump_channels();
        return Ok(());
    }

    if args.dump_smc {
        return run_dump_smc();
    }

    if args.json {
        run_json(args.interval)
    } else {
        run_tui(args.interval)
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

fn run_json(interval_ms: u64) -> Result<()> {
    // No SIGINT handler on purpose: JSON mode has nothing to clean up, so the
    // default disposition (die at once, even while blocked on a slow reader)
    // is what we want. A handler that calls `process::exit` is not
    // async-signal-safe: it aborts when it interrupts a write to stdout.
    // Everything the sampler can read: the JSON lists every sensor.
    let sampler = start_sampler(interval_ms, SamplerOptions::default());
    let mut out = stdout().lock();
    loop {
        std::thread::sleep(Duration::from_millis(interval_ms));
        if let Err(e) = write_json_line(&mut out, &sampler.snapshot()) {
            // A reader that has seen enough and closed the pipe
            // (`macpow --json | head -1`) is a normal way to stop.
            return match e.kind() {
                io::ErrorKind::BrokenPipe => Ok(()),
                _ => Err(e.into()),
            };
        }
    }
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
        stdout().execute(EnableMouseCapture)?;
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
    Ok(if poll_fd.revents & libc::POLLIN != 0 {
        TerminalInput::Ready
    } else {
        TerminalInput::Quiet
    })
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
        Ok(TerminalInput::Gone) | Err(_) => None,
    }
}

/// Waits for terminal input until `deadline`. Returns `None` when the deadline
/// passes first, a termination signal arrives or the terminal goes away;
/// `TERMINATE` is set in the last two cases.
///
/// `keyboard` is what [`watched_keyboard`] found when the TUI started. Asking
/// again here would be asking a terminal that may be gone by now, and one that
/// is gone no longer counts as a terminal.
fn next_event(deadline: Instant, keyboard: Option<libc::c_int>) -> io::Result<Option<Event>> {
    // Not waited for the first time round: crossterm may hold events it has
    // already parsed, and the keyboard is looked at once even when the
    // deadline has passed, so that slow frames cannot starve it.
    let mut wait = Duration::ZERO;
    loop {
        let crossterm_wait = match keyboard {
            Some(fd) => {
                if wait_for_terminal(fd, wait)? == TerminalInput::Gone {
                    // Nobody is left to tell us to stop.
                    TERMINATE.store(true, Ordering::Relaxed);
                }
                // Checked before crossterm is asked, not only after: the
                // signal that set it may be the SIGHUP of a terminal on its
                // way out, which crossterm must not be given to read.
                if TERMINATE.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                Duration::ZERO
            }
            None => wait,
        };
        if event::poll(crossterm_wait)? {
            return event::read().map(Some);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || TERMINATE.load(Ordering::Relaxed) {
            return Ok(None);
        }
        wait = left.min(SIGNAL_CHECK);
    }
}

fn run_tui(interval_ms: u64) -> Result<()> {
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
    let mut terminal = ManuallyDrop::new(Terminal::new(CrosstermBackend::new(stdout()))?);
    let mut app = App::new(interval_ms);
    // Show the still empty screen before starting the sampler: its start-up
    // reads take several hundred milliseconds.
    terminal.draw(|f| app.draw(f))?;
    let sampler = start_sampler(interval_ms, App::SAMPLER_OPTIONS);
    let keyboard = watched_keyboard();
    let sample_period = Duration::from_millis(interval_ms);
    // Quick initial snapshot shortly after startup so sources that read
    // immediately (Battery, SMC, Display, Keyboard, Memory, WiFi) appear
    // without waiting a full `--interval`.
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
        if app.take_dirty() {
            terminal.draw(|f| app.draw(f))?;
        }
        let deadline = next_sample.min(next_draw);
        match next_event(deadline, keyboard)? {
            Some(Event::Key(key)) if key.kind == KeyEventKind::Press && app.handle_key(key) => {
                break;
            }
            Some(Event::Mouse(mouse)) => app.handle_mouse(mouse),
            Some(Event::Resize(_, _)) => app.mark_dirty(),
            _ => {}
        }
    }
    Ok(())
}

/// Dump every SMC key in the same format as `iSMC raw`, so the output can be
/// diffed against existing dumps in `dkorunic/iSMC/reports/`.
fn run_dump_smc() -> Result<()> {
    let mut smc =
        macpow::smc::SmcConnection::open().map_err(|e| anyhow::anyhow!("SMC open failed: {e}"))?;
    let entries = smc.dump_all();
    if entries.is_empty() {
        eprintln!("SMC: no keys returned (kernel may have refused enumeration)");
        return Ok(());
    }
    for e in &entries {
        let hex = e.bytes_hex();
        let decoded = e.decoded();
        if decoded.is_empty() {
            println!("  {}  [{:<4}]  (bytes {})", e.key, e.data_type, hex);
        } else {
            println!(
                "  {}  [{:<4}]  {} (bytes {})",
                e.key, e.data_type, decoded, hex
            );
        }
    }
    Ok(())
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
    fn l_key_steps_through_multiples_of_the_sampling_interval() {
        // The default keeps the steps the key always had.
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
}
