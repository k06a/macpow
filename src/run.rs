//! The energy of one command: `macpow run -- <command>`.
#![forbid(unsafe_code)]
//!
//! The command runs while the sampler does; [`TreeMeter`] picks the command
//! and its descendants out of every process snapshot and adds up what the
//! tracker attributed to them, the same attribution the TUI shows per
//! process. [`RunReport`] turns that into the summary.
//!
//! Three things keep the result an estimate (`≈`):
//!
//! * the attribution itself is a model: the measured CPU, GPU, DRAM and SSD
//!   power is divided among processes by the kernel's per-process counters;
//! * processes are seen at the sampler's scans. What a process used after
//!   the last scan that saw it is not seen, and a process that starts and
//!   ends between two scans is not seen at all;
//! * a descendant is recognised through its parent, so one whose parent was
//!   never seen is not counted either.
//!
//! The second and third are measured: the kernel reports the exact CPU time
//! of the command and the descendants it waited for, and the report says
//! how much of it the scans saw. The CPU energy is scaled up for the rest.

use crate::types::ProcessPower;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Energy by component in millijoules, and CPU time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub cpu_mj: f64,
    /// The part of `cpu_mj` used on the cores of the high tier.
    pub cpu_high_mj: f64,
    pub cpu_low_mj: f64,
    pub gpu_mj: f64,
    pub dram_mj: f64,
    pub ssd_mj: f64,
    pub cpu_ns: u64,
}

impl Usage {
    fn of(p: &ProcessPower) -> Self {
        Self {
            cpu_mj: p.cpu_energy_mj,
            cpu_high_mj: p.pcpu_energy_mj,
            cpu_low_mj: p.ecpu_energy_mj,
            gpu_mj: p.gpu_energy_mj,
            dram_mj: p.dram_energy_mj,
            ssd_mj: p.ssd_energy_mj,
            cpu_ns: p.session_cpu_ns,
        }
    }

    pub fn total_mj(&self) -> f64 {
        self.cpu_mj + self.gpu_mj + self.dram_mj + self.ssd_mj
    }

    fn add(&mut self, other: &Usage) {
        self.cpu_mj += other.cpu_mj;
        self.cpu_high_mj += other.cpu_high_mj;
        self.cpu_low_mj += other.cpu_low_mj;
        self.gpu_mj += other.gpu_mj;
        self.dram_mj += other.dram_mj;
        self.ssd_mj += other.ssd_mj;
        self.cpu_ns += other.cpu_ns;
    }

    /// Whether the tracker started this process's row over: its session
    /// figures only ever grow otherwise.
    fn is_before(&self, earlier: &Usage) -> bool {
        self.cpu_ns < earlier.cpu_ns || self.total_mj() < earlier.total_mj()
    }
}

/// One process of the tree: what it has used up to the last snapshot.
#[derive(Default)]
struct Member {
    /// What was on its row each time the tracker started the row over (a
    /// process that calls exec comes back under a new name, from zero).
    banked: Usage,
    last: Usage,
}

/// Adds up what a command and its descendants use, from process snapshots.
pub struct TreeMeter {
    root_pid: i32,
    /// By pid and kernel start time: a pid alone can be reused.
    members: HashMap<(i32, u64), Member>,
}

impl TreeMeter {
    pub fn new(root_pid: i32) -> Self {
        Self {
            root_pid,
            members: HashMap::new(),
        }
    }

    /// Takes in one snapshot of all tracked processes
    /// (`Metrics::process_candidates`).
    pub fn observe(&mut self, processes: &[ProcessPower]) {
        // Who belongs: the command, and every process whose parent belongs.
        // Parents are not listed before their children, so repeat until a
        // pass adds nobody.
        loop {
            let member_pids: HashSet<i32> = processes
                .iter()
                .filter(|p| self.members.contains_key(&(p.pid, p.start_abstime)))
                .map(|p| p.pid)
                .collect();
            let mut added = false;
            for p in processes {
                let key = (p.pid, p.start_abstime);
                // (Pids below 1 are the tracker's rows for what is no single
                // process.)
                if p.pid < 1 || self.members.contains_key(&key) {
                    continue;
                }
                if p.pid == self.root_pid || member_pids.contains(&p.ppid) {
                    self.members.insert(key, Member::default());
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        for p in processes {
            if let Some(member) = self.members.get_mut(&(p.pid, p.start_abstime)) {
                let now = Usage::of(p);
                if now.is_before(&member.last) {
                    let last = member.last;
                    member.banked.add(&last);
                }
                member.last = now;
            }
        }
    }

    /// Everything the tree has used so far.
    pub fn usage(&self) -> Usage {
        let mut total = Usage::default();
        for member in self.members.values() {
            total.add(&member.banked);
            total.add(&member.last);
        }
        total
    }

    /// How many processes of the tree were seen.
    pub fn processes(&self) -> usize {
        self.members.len()
    }
}

/// How a command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl Exit {
    /// The exit status a shell reports for it, and `macpow run` passes on.
    pub fn status(&self) -> i32 {
        match *self {
            Exit::Code(code) => code,
            Exit::Signal(signal) => 128 + signal,
        }
    }
}

/// All that is known about one run when it has ended.
#[derive(Clone, Debug)]
pub struct RunReport {
    pub command: String,
    pub wall: Duration,
    pub exit: Exit,
    /// What the scans saw of the tree.
    pub seen: Usage,
    pub processes: usize,
    /// CPU time of the command and the descendants it waited for, from the
    /// kernel (`wait4`).
    pub cpu_time: Duration,
    /// Energy the whole Mac used in the same time, in millijoules, where
    /// the SMC measures it.
    pub machine_mj: Option<f64>,
    /// Names of the low and the high CPU tier.
    pub tier_names: [String; 2],
    /// The period of the scans, for the message of a run they missed.
    pub scan_period: Duration,
}

impl RunReport {
    /// The share of the command's CPU time that the scans saw, 0 to 1.
    /// `None` if the kernel reports no CPU time to compare with.
    pub fn coverage(&self) -> Option<f64> {
        let exact = self.cpu_time.as_nanos() as f64;
        (exact > 0.0).then(|| (self.seen.cpu_ns as f64 / exact).min(1.0))
    }

    /// The best estimate of what the command used: what was seen, with the
    /// CPU energy scaled up to the whole CPU time at the same joules per
    /// second of CPU time. GPU, DRAM and SSD energy are not scaled: they do
    /// not follow CPU time.
    pub fn estimate(&self) -> Usage {
        let mut usage = self.seen;
        if let Some(coverage) = self.coverage().filter(|c| *c > 0.0 && *c < 1.0) {
            usage.cpu_mj /= coverage;
            usage.cpu_high_mj /= coverage;
            usage.cpu_low_mj /= coverage;
        }
        usage
    }

    /// The summary, a few lines of text ending with a newline.
    pub fn render(&self) -> String {
        let wall_s = self.wall.as_secs_f64();
        let ended = match self.exit {
            Exit::Code(code) => format!("exit status {code}"),
            Exit::Signal(signal) => format!("killed by signal {signal}"),
        };
        let mut out = format!(
            "macpow: {}: {}, {ended}\n",
            self.command,
            fmt_seconds(wall_s)
        );
        let average = |mj: f64| {
            if wall_s > 0.0 {
                format!("{:.2} W average", mj / 1000.0 / wall_s)
            } else {
                "no time to average over".into()
            }
        };

        if self.processes == 0 || (self.seen.total_mj() == 0.0 && self.seen.cpu_ns == 0) {
            out += &format!(
                "  energy  not measured: no scan saw the command at work (one runs every {} ms)\n",
                self.scan_period.as_millis()
            );
        } else {
            let usage = self.estimate();
            let [low, high] = &self.tier_names;
            out += &format!(
                "  energy  ≈ {}  (≈ {})\n",
                fmt_joules(usage.total_mj()),
                average(usage.total_mj())
            );
            out += &format!(
                "    CPU   ≈ {}  ({high} {}, {low} {})\n",
                fmt_joules(usage.cpu_mj),
                fmt_joules(usage.cpu_high_mj),
                fmt_joules(usage.cpu_low_mj)
            );
            out += &format!("    GPU   ≈ {}\n", fmt_joules(usage.gpu_mj));
            out += &format!("    DRAM  ≈ {}\n", fmt_joules(usage.dram_mj));
            out += &format!("    SSD   ≈ {}\n", fmt_joules(usage.ssd_mj));
            let processes = match self.processes {
                1 => "1 process".to_string(),
                n => format!("{n} processes"),
            };
            out += &match self.coverage() {
                Some(coverage) if coverage < 0.995 => format!(
                    "  seen    {processes} and {:.0} % of the command's {} of CPU time; \
                     the CPU energy is scaled up for the rest\n",
                    coverage * 100.0,
                    fmt_seconds(self.cpu_time.as_secs_f64())
                ),
                Some(_) => format!(
                    "  seen    {processes} and all of the command's {} of CPU time\n",
                    fmt_seconds(self.cpu_time.as_secs_f64())
                ),
                None => format!("  seen    {processes}\n"),
            };
        }
        if let Some(machine_mj) = self.machine_mj {
            out += &format!(
                "  whole Mac in that time: {}  ({})\n",
                fmt_joules(machine_mj),
                average(machine_mj)
            );
        }
        out
    }
}

/// `850 mJ`, `12.34 J`, `153.2 J`, `12.35 kJ`: three or four digits.
pub fn fmt_joules(mj: f64) -> String {
    let j = mj / 1000.0;
    if j < 0.9995 {
        format!("{mj:.0} mJ")
    } else if j < 99.995 {
        format!("{j:.2} J")
    } else if j < 9999.95 {
        format!("{j:.1} J")
    } else {
        format!("{:.2} kJ", j / 1000.0)
    }
}

fn fmt_seconds(s: f64) -> String {
    if s < 0.9995 {
        format!("{:.0} ms", s * 1000.0)
    } else if s < 99.995 {
        format!("{s:.2} s")
    } else {
        format!("{s:.1} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process row: pid, start time, parent, CPU J, CPU seconds.
    fn row(pid: i32, start: u64, ppid: i32, cpu_j: f64, cpu_s: f64) -> ProcessPower {
        ProcessPower {
            pid,
            start_abstime: start,
            ppid,
            alive: true,
            energy_mj: cpu_j * 1000.0,
            cpu_energy_mj: cpu_j * 1000.0,
            pcpu_energy_mj: cpu_j * 750.0,
            ecpu_energy_mj: cpu_j * 250.0,
            session_cpu_ns: (cpu_s * 1e9) as u64,
            ..Default::default()
        }
    }

    #[test]
    fn the_command_and_its_descendants_are_counted_and_nobody_else() {
        let mut meter = TreeMeter::new(100);
        // Listed child first: the tree is found whatever the order.
        meter.observe(&[
            row(102, 30, 101, 1.0, 0.1),
            row(101, 20, 100, 2.0, 0.2),
            row(100, 10, 50, 4.0, 0.4),
            // The shell that started the command, and another child of it.
            row(50, 1, 1, 100.0, 9.0),
            row(60, 2, 50, 100.0, 9.0),
            // The tracker's row for the kernel.
            row(-1, 0, 1, 100.0, 9.0),
        ]);
        assert_eq!(meter.processes(), 3);
        let usage = meter.usage();
        assert_eq!(usage.cpu_mj, 7000.0);
        assert_eq!((usage.cpu_high_mj, usage.cpu_low_mj), (5250.0, 1750.0));
        assert_eq!(usage.cpu_ns, 700_000_000);
    }

    #[test]
    fn a_process_that_is_gone_keeps_what_it_used() {
        let mut meter = TreeMeter::new(100);
        meter.observe(&[row(100, 10, 50, 1.0, 0.1), row(101, 20, 100, 2.0, 0.2)]);
        // The child has left the list; a later child of the command joins.
        meter.observe(&[row(100, 10, 50, 1.5, 0.15), row(103, 40, 100, 0.5, 0.05)]);
        assert_eq!(meter.processes(), 3);
        assert_eq!(meter.usage().cpu_mj, 4000.0);

        // Its pid is used again by a process that is no descendant: not
        // counted, and the child's figures stand.
        meter.observe(&[row(100, 10, 50, 1.5, 0.15), row(101, 99, 1, 50.0, 5.0)]);
        assert_eq!(meter.processes(), 3);
        assert_eq!(meter.usage().cpu_mj, 4000.0);
    }

    #[test]
    fn a_row_started_over_adds_to_what_it_held_before() {
        // The tracker starts the row of a process over when it calls exec.
        let mut meter = TreeMeter::new(100);
        meter.observe(&[row(100, 10, 50, 3.0, 0.3)]);
        meter.observe(&[row(100, 10, 50, 0.0, 0.0)]);
        meter.observe(&[row(100, 10, 50, 1.0, 0.1)]);
        let usage = meter.usage();
        assert_eq!(meter.processes(), 1);
        assert_eq!((usage.cpu_mj, usage.cpu_ns), (4000.0, 400_000_000));
    }

    fn report(seen: Usage, processes: usize, cpu_time_s: f64) -> RunReport {
        RunReport {
            command: "make test".into(),
            wall: Duration::from_secs(10),
            exit: Exit::Code(0),
            seen,
            processes,
            cpu_time: Duration::from_secs_f64(cpu_time_s),
            machine_mj: Some(250_000.0),
            tier_names: ["Performance".into(), "Super".into()],
            scan_period: Duration::from_millis(100),
        }
    }

    #[test]
    fn cpu_energy_is_scaled_to_the_cpu_time_the_scans_missed() {
        let seen = Usage {
            cpu_mj: 60_000.0,
            cpu_high_mj: 45_000.0,
            cpu_low_mj: 15_000.0,
            gpu_mj: 4_000.0,
            dram_mj: 2_000.0,
            ssd_mj: 500.0,
            cpu_ns: 15_000_000_000,
        };
        // 15 of 20 CPU seconds seen: a third more CPU energy than was seen.
        let run = report(seen, 42, 20.0);
        assert_eq!(run.coverage(), Some(0.75));
        let usage = run.estimate();
        assert_eq!(usage.cpu_mj, 80_000.0);
        assert_eq!((usage.cpu_high_mj, usage.cpu_low_mj), (60_000.0, 20_000.0));
        assert_eq!(
            (usage.gpu_mj, usage.dram_mj, usage.ssd_mj),
            (4_000.0, 2_000.0, 500.0)
        );
        assert_eq!(
            run.render(),
            "macpow: make test: 10.00 s, exit status 0\n\
             \x20 energy  ≈ 86.50 J  (≈ 8.65 W average)\n\
             \x20   CPU   ≈ 80.00 J  (Super 60.00 J, Performance 20.00 J)\n\
             \x20   GPU   ≈ 4.00 J\n\
             \x20   DRAM  ≈ 2.00 J\n\
             \x20   SSD   ≈ 500 mJ\n\
             \x20 seen    42 processes and 75 % of the command's 20.00 s of CPU time; \
             the CPU energy is scaled up for the rest\n\
             \x20 whole Mac in that time: 250.0 J  (25.00 W average)\n"
        );

        // Seen in full, or more than the kernel counts (a descendant the
        // command did not wait for): nothing is scaled, and nothing down.
        for cpu_time_s in [15.0, 12.0] {
            let run = report(seen, 42, cpu_time_s);
            assert_eq!(run.coverage(), Some(1.0));
            assert_eq!(run.estimate(), seen);
            assert!(run.render().contains("and all of the command's"));
        }
    }

    #[test]
    fn a_command_no_scan_saw_is_reported_as_not_measured() {
        let mut run = report(Usage::default(), 0, 0.004);
        run.wall = Duration::from_millis(6);
        run.exit = Exit::Signal(9);
        run.machine_mj = None;
        assert_eq!(
            run.render(),
            "macpow: make test: 6 ms, killed by signal 9\n\
             \x20 energy  not measured: no scan saw the command at work (one runs every 100 ms)\n"
        );
        assert_eq!(run.exit.status(), 137);
        assert_eq!(run.estimate(), Usage::default());
    }

    #[test]
    fn joules_and_seconds_keep_three_or_four_digits() {
        assert_eq!(fmt_joules(0.0), "0 mJ");
        assert_eq!(fmt_joules(999.4), "999 mJ");
        assert_eq!(fmt_joules(999.6), "1.00 J");
        assert_eq!(fmt_joules(12_345.0), "12.35 J");
        assert_eq!(fmt_joules(99_996.0), "100.0 J");
        assert_eq!(fmt_joules(153_240.0), "153.2 J");
        assert_eq!(fmt_joules(9_999_960.0), "10.00 kJ");
        assert_eq!(fmt_joules(12_345_000.0), "12.35 kJ");
        assert_eq!(fmt_seconds(0.0124), "12 ms");
        assert_eq!(fmt_seconds(0.9996), "1.00 s");
        assert_eq!(fmt_seconds(12.414), "12.41 s");
        assert_eq!(fmt_seconds(99.996), "100.0 s");
    }
}
