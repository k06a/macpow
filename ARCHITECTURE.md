# `macpow` — Architecture & Engineering Constitution

This document defines the architecture, epistemic telemetry model, memory/CPU/I/O invariants, `unsafe` quarantine boundaries, and mandatory pre-release quality gates of `macpow`.

---

## 1. Core Engineering Policies

### 1.1 Zero Legacy Code & Zero Tech Debt
- **Single Source of Truth**: Every domain concept, cumulative integration rule, and UI state flag has exactly one canonical implementation. Superseded code paths, compatibility shims (such as old module aliases or unused CSV parser dialects), dead helpers, and `#[allow(dead_code)]` / `#[allow(clippy::...)]` suppressions are deleted immediately rather than kept "just in case".
- **Single Compilation Unit**: Both the core telemetry library and the `cli`-gated TUI modules (`app`, `ui::*`) live in `libmacpow` (`src/lib.rs`), while `src/main.rs` contains only CLI argument dispatch, terminal lifecycle guards (`TuiMode`), signal handling, and the `FastTtyBackend` event loop. Nothing is compiled twice.
- **Locked Lint & Dependency Policy**: `[lints.clippy]` in `Cargo.toml` applies identically in editors, local builds, and CI (`cargo clippy --all-targets --locked -- -D warnings`). Every dependency version in `Cargo.lock` must pass a 7-day supply-chain cooldown check (`.github/scripts/lock-age.py`).

### 1.2 Strict `unsafe` Quarantine (`#![forbid(unsafe_code)]`)
`unsafe` is permitted **strictly and exclusively** at direct OS C / Objective-C FFI boundaries where macOS kernel or framework APIs (`IOKit`, `IOReport`, `CoreFoundation`, `CoreGraphics`, `CoreWLAN`, `SkyLight`, `Carbon`, `libproc`, POSIX TTY `poll`/`ioctl`/`signal`) expose no safe Rust interface.

1. **Compiler-Enforced Pure Safe Layer (`#![forbid(unsafe_code)]`)**:
   - `src/types.rs` (all telemetry data structures and Kirchhoff helpers)
   - `src/sma.rs` (time-weighted sliding window estimator)
   - `src/clpc.rs` (AppleCLPC report ID tables and lookup logic)
   - `src/diagnostics.rs` (what `--dump`, `--dump-smc` and `--report` may publish: redaction of the SMC keys that identify the machine or are not known to be harmless, and the search of a finished dump for its identifiers)
   - `src/run.rs` (`macpow run`: adding up the attribution over a command's process tree, and its summary)
   - `src/app.rs` (interactive state machine, navigation, selection persistence, session reports)
   - `src/ui/*` (`mod.rs`, `explain.rs`, `format.rs`, `state.rs`, `temp_map.rs`, `tree.rs`, `render.rs` — the entire 9,500+ line UI, history buffer, tree builder, and frame renderer)
   - `benches/ui_and_pipeline.rs` (deterministic benchmark suite)
2. **Quarantined FFI Boundary Rules**:
   - Never use `unsafe` for slice indexing (`get_unchecked`), UTF-8 conversion (`from_utf8_unchecked`), pointer-to-slice casts replaceable by safe iteration, or redundant `unsafe impl Send`/`Sync` when fields are already auto-`Send`.
   - Every `unsafe` block in the FFI layer (`cf_utils`, `iokit_ffi`, `ioreport`, `smc`, `battery`, `topology`, `peripherals`, `io_counters`, `metrics`, `process_power`, `process_utils`, `main`) must wrap the smallest possible FFI surface, validate null/length/type-ID returns (`CFGetTypeID`) before dereferencing, release owned CoreFoundation/IOKit handles (`CFRelease` / `IOObjectRelease`) on all paths, and document its preconditions.
   - The documentation is checked, not left to review: every `unsafe` block and `unsafe impl` carries a `// SAFETY:` comment saying why it is sound, and every `unsafe fn` a `# Safety` section stating what its caller must guarantee. `clippy::undocumented_unsafe_blocks` (enabled in `[lints.clippy]`) and `clippy::missing_safety_doc` (clippy's default, no longer allowed away) turn a missing one into a failure of step 3 of the release pipeline. A comment says what was verified; where a private function's signature is only assumed (`DisplayServices`, `CoreDisplay`, `SkyLight`), it says so.

---

## 2. Layered System Architecture

```
┌────────────────────────────────────────────────────────────────────────────┐
│  Layer 4: Terminal Loop & Synchronized Frame Transport (`src/main.rs`)     │
│  • Raw TTY + DEC Mode 2026 (`?2026h`..`?2026l`) 256 KB buffered single-    │
│    syscall flush (`FastTtyBackend`)                                        │
│  • 125 Hz (8 ms) VSync event coalescing, `FIONREAD == 0` PTY EOF guard,    │
│    `?1000h+?1002h+?1006h` SGR mouse without hover-storm tracking           │
├────────────────────────────────────────────────────────────────────────────┤
│  Layer 3: Pure Safe Application & UI Engine (`#![forbid(unsafe_code)]`)    │
│  • `src/app.rs`: Input controller, cross-tab process pinning, reports      │
│  • `src/ui/state.rs`: Reusable slot pools, `HistoryBuf::{Uniform, Ring}`,  │
│    phase-lag-free Kirchhoff accumulators, `PowerPrefix` registry           │
│  • `src/ui/tree.rs`: Supply, Hardware, and 5-tab Software tree projection  │
│  • `src/ui/render.rs`: Sticky headers, sparklines, bar charts, Inspector   │
│  • `src/ui/format.rs` & `temp_map.rs`: Adaptive units & die sensor mapping │
├────────────────────────────────────────────────────────────────────────────┤
│  Layer 2: Asynchronous Snapshot Aggregator (`src/metrics.rs`)              │
│  • Independent periodic sampler threads per hardware/OS source             │
│  • One `Mutex<Metrics>`: a source holds it only to store a reading, and    │
│    `Sampler::snapshot` only to clone; no source waits for another's read   │
│  • Monotonic `CumulativeTotals` integrated at native source cadence        │
│  • `Arc<Vec<ProcessPower>>` hands the process list over without a copy     │
├────────────────────────────────────────────────────────────────────────────┤
│  Layer 1: macOS Kernel & Hardware FFI Adapters                             │
│  • `ioreport.rs` + `clpc.rs`: `IOReport` Energy Model, CLPC, PMP DVFS      │
│  • `smc.rs`: `AppleSMC` `PSTR`/`PDTR`/VRM/SSD/5V rails, fans, thermals     │
│  • `battery.rs`: `AppleSmartBattery` + USB-PD PDO negotiation & port draw  │
│  • `process_power.rs`: `proc_pid_rusage` v6, GPU ns of the `IOAccelerator` │
│    user clients, causal `ppid`/responsibility trees, `CGWindow`,           │
│    `PROCARGS2`                                                             │
│  • `io_counters.rs`: `getifaddrs` 32-bit interface counters (read at least │
│    twice a second, so they cannot wrap unseen), `IOBlockStorageDriver`,    │
│    `nettop` `-J`, `PROC_PIDFDSOCKETINFO` scanner, bounded `DnsResolver`    │
│  • `peripherals.rs` & `topology.rs`: CoreWLAN, Bluetooth, USB, `arm-io`    │
└────────────────────────────────────────────────────────────────────────────┘
```

---

## 3. Epistemic Telemetry & Kirchhoff Conservation Contract

`macpow` never conflates direct physical rail readings with modeled or attributed quantities. Every power (`W` / `mW`) and energy (`Wh` / `mWh`) figure across tree rows, bottom chart titles (`SessionState::prefix_by_key`), contextual Inspector strips, and clipboard session reports (`y`) carries explicit provenance (`PowerPrefix`):

| Prefix | Enum Variant | Physical / Epistemic Meaning | Examples |
|--------|--------------|------------------------------|----------|
| *(none)* | `PowerPrefix::Exact` | Direct hardware accumulator or SMC power shunt | `SMC PSTR` (`system`), `PDTR` (`adapter`), `AppleSmartBattery` (`V × I`), `CLPC`/`IOReport` SoC rails, `VRM` (`vrm_in − soc_total`), SMC-measured `SSD`/`Display`/`Fans` |
| `≈` | `PowerPrefix::Estimated` | Physical model or proportional software attribution | Per-core DVFS/PMP weights (`≈0.344 W`), `Rest of System` (`PSTR − accounted`), the stages of the VRM (its loss split by their share of the input), the battery's power while on battery (it follows `PSTR`; the gauge published a new reading only every 17 to 60 s when measured), PWM/RPM³ models when SMC rail is absent, and **all `Software` power & energy rows** (`All Processes`, app groups, subfolders, single PIDs, and per-process `CPU`/`GPU`/`DRAM`/`SSD` shares) |
| `≤` | `PowerPrefix::MaxBound` | Bus descriptor upper bound without live port telemetry | USB `bMaxPower` (`5V × mA`) when neither the `PUSB` rail nor the port controllers report power. A bound is shown on its row and is **not** part of `Connectivity & Ports` or of what `Rest of System` is the remainder of |
| `n/a` | Unavailable | No source for the value on this system | A rail the OS gates without a fallback, CPU power without a live source, the VRM loss while the SoC total lacks rails, every SoC or SMC figure in a virtual machine |

A sensor that exists and reads `0 W` is a measurement: which sensors a Mac has is taken from the SMC key table (`SmcSensors`), not from whether the reading is above zero.

The sign and the session totals of the battery follow the direction of its current, not whether an adapter is attached: a battery can discharge on a charger that is weaker than the load.

### Kirchhoff Energy Balance (`vrm_input_wh`)
Because SMC (`vrm_input_w`) and `IOReport` (`soc.total_w`) sample on separate threads, integrating `max(0, vrm_input_w - soc.total_w)` sample-by-sample would introduce positive phase-lag rectification bias and over-account VRM loss energy. Instead, `metrics.rs` integrates the VRM input (`vrm_input_wh`) and the SoC energy of the same time (`vrm_soc_wh`), both only while the loss can be told (`Metrics::vrm_loss_known`: the SoC total covers every rail), and `SessionState::vrm_loss_wh` computes:
\[E_{\text{VRM\_loss}} = \max\!\bigl(0,\ \Delta E_{\text{VRM\_in}} - \Delta E_{\text{SoC\_all}}\bigr)\]
ensuring `SoC + VRM + Display + Storage + Connectivity + Cooling + Rest of System` conserves total `SMC PSTR` energy (`100%`) without rectification drift.

For the same reason the system total is `PSTR` as read, not `max(PSTR, soc.total_w)`. The two are read at different moments, so under a bursty load the SoC row can momentarily show more watts than the system row above it; the energies stay consistent.

---

## 4. Performance & Resource Budgets

A budget here is a number a test enforces. The live budgets (1 to 4, and the PTY round trip of 5) are enforced by `tests/release_profile.rs`, whose `Budgets::for_this_run` is the one place they are defined; the table at the top of that file and this section must say the same. Two of them are looser on a hosted CI runner (`CI` is set) than on a developer's Mac: a shared virtual machine adds scheduling jitter and system-library writes that are not `macpow`'s. The figures given as "measured" are from the run that set the local budgets: an M5 Max with about 440 processes, `--release`, `--interval 250`.

| Budget | Local | Hosted CI | Measured |
|--------|-------|-----------|----------|
| Steady-state CPU, share of one core | `<= 30 %` | `<= 30 %` | `8–10 %` |
| Physical footprint (`ri_phys_footprint`) | `<= 64 MiB` | `<= 64 MiB` | `20–24 MiB` |
| Footprint growth under input stress | `<= 6 MiB` | `<= 6 MiB` | `0.5–1.1 MiB` |
| TCP sockets, at every sample | `0` | `0` | `0` |
| Descriptors of its own / gained under stress | `<= 64` / `<= 8` | `<= 64` / `<= 8` | `9` / `3` |
| Bytes written to disk | `0` | `<= 4096` | `0` |
| PTY round trip, p95 | `<= 25 ms` | `<= 50 ms` | `6.5–7.8 ms` |

(A debug build is not what ships; the same test gives it `55 %` CPU and `80 ms`.)

1. **Memory Footprint & Zero-Leak Guarantee**:
   - **Mechanisms**:
     - `SessionState` recycles `&'static str` series keys through bounded free-lists (`free_proc_slots`, `free_group_slots`, `free_sub_slots`, `free_endpoint_slots`) upon process exit or 64-tick sweep.
     - `HistoryBuf::Uniform { val, len }` stores constant series (such as idle process RAM) inline in **0 heap bytes**; `HistoryBuf::Ring` holds at most as many samples as a chart can show: the wider of the terminal and of the widest screen (`max_screen_chart_cols()`, `240..=512`), `240..=1024` in all. A series that has decayed to zero is dropped unless it is pinned.
2. **CPU Utilization**:
   - **Mechanisms**: `Arc<Vec<ProcessPower>>` shares the process list without copying it; `PROC_PIDFDSOCKETINFO` scans are restricted to active/networked user PIDs and skip idle system worker pools; `PROCARGS2` / `CGWindow` lookups are cached per process; a series that is zero and has no history takes no memory and no work (`push_history_sparse`).
3. **Network & File-Descriptor Hygiene**:
   - `macpow` opens **no TCP (`SOCK_STREAM`) socket of its own**, has no telemetry and sends nothing to any host of its authors.
   - **What does leave the machine**: host names for the `Net⁴` tab. The TUI asks the system resolver (`mDNSResponder`, so the queries are that daemon's traffic, not a socket of `macpow`) for
     - a reverse (PTR) lookup of each public remote address a scanned process is connected to;
     - a forward lookup of each host name found on a process command line: URL authorities, `--host`-style flags, `user@host`, the host argument of `ssh` / `scp` / `sftp`, and positional arguments of network tools (`curl`, `ping`, …) that do not look like file names.
   - **What is never looked up**: loopback, multicast, link-local and private addresses (RFC 1918, `100.64.0.0/10`, `fc00::/7`), which are named from `/etc/hosts`, `~/.ssh/config` and command-line hints or shown by address; addresses in the ranges of the built-in owner table; anything at all in `--json` mode, whose output has no per-host breakdown (`SamplerOptions::process_net_endpoints` is off there); anything at all with `--no-dns` (`SamplerOptions::dns_lookups` off: `DnsResolver::offline` has no worker thread and queues nothing, names hosts from `/etc/hosts`, the addresses in `~/.ssh/config` and the built-in table, and shows the rest by address).
   - **Bounds** (`DnsResolver`): one worker thread; at most 256 lookups queued (reverse and forward together); 1,024 reverse and 512 forward answers kept, least recently used evicted first.
4. **Disk Hygiene**:
   - `macpow` writes nothing to disk in TUI mode: no log, no cache, no configuration (`Δri_diskio_byteswritten`, see the table).
5. **Interactive Responsiveness**:
   - The live PTY round trip is in the table above. The in-process stages have budgets of their own, enforced by the unit test `interactive_scroll_tab_switch_and_click_latency_quality_gate` on a 550-process tree: key scroll `p95 <= 2.5 ms`, mouse-wheel + full ANSI serialization `p95 <= 4.0 ms` (`> 250 FPS`), row click `p95 <= 3.5 ms`, mode tab switch `p95 <= 8.0 ms`.

---

## 5. Mandatory Release Verification Suite

Every change and every tagged release (`v*`) must pass the verification pipeline. `./scripts/release-check.sh` is its one definition and runs all of it; it needs a real Apple Silicon Mac. `.github/workflows/ci.yml` runs the same steps on a hosted runner, which is a virtual machine without IOReport, the SMC, a battery or a display, and therefore **skips**:

- the hardware tests: of `cargo test --locked` it runs only `--lib --bins --test cf_utils --test cli`. Everything else in `tests/` (`integration`, `smc`, `smc_denied`, `ioreport_unavailable`, `battery_registry`, `display`, `gpu_freq`, `network_link`, `process_energy`, `static_info`, `system_stats`, `tool_paths`, `usb_power_out`) runs only locally;
- the `data_sources` benchmark, which times reads of that hardware.

A change to how hardware is read is therefore verified only by running the script on a Mac.

1. **Dependency Age, Formatting & Lints**:
   - `python3 -I .github/scripts/lock-age.py Cargo.lock 7`
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets --locked -- -D warnings`
   - `cargo check --locked --no-default-features --lib`
2. **Unit & Hardware Integration Tests (`cargo test --locked`)**:
   - Library unit tests (`src/*`): battery layouts, CLPC tables, IOReport gating/DVFS/PMP estimators, SMC key codecs, process energy calibration, causal grouping, `nettop` & PTR normalization, `TimeSma`.
   - Application & UI unit tests (`src/app.rs`, `src/main.rs`): full `Expand All` Hardware/Software epistemic invariants, cross-tab process retention, layout-independent shortcuts, DEC 2026 `FastTtyBackend`, slot recycling, and 550-process latency gates.
   - Live macOS integration tests (`tests/*.rs`): `integration`, `cli`, `cf_utils`, `smc`, `smc_denied`, `ioreport_unavailable`, `battery_registry`, `display`, `gpu_freq`, `network_link`, `process_energy`, `static_info`, `system_stats`, `tool_paths`, `usb_power_out`.
3. **Criterion Benchmarks (`cargo bench`)**:
   - `benches/ui_and_pipeline.rs`: deterministic 500-process UI ingest, 5-mode tree construction, `136×48` Retina frame render, 800-socket `nettop` parse, PTR normalization, and `TimeSma`.
   - `benches/data_sources.rs`: per-source hardware polling latency (`IOReport`, `SMC`, `SmartBattery`, `CoreWLAN`, `Bluetooth`, `USB`, `proc_pid_rusage`).
4. **Live Release Resource Profiler (`tests/release_profile.rs`)**:
   - `cargo test --release --locked --test release_profile -- --nocapture`
   - Instruments a live PTY child process via XNU `proc_pid_rusage(RUSAGE_INFO_V4)` and `proc_pidinfo(PROC_PIDLISTFDS)` / `PROC_PIDFDSOCKETINFO` to enforce CPU, memory footprint, leak slope, zero-TCP, FD count, zero-disk-write, and PTY p95 latency budgets.
5. **LLVM Source-Based Coverage (`./scripts/release-check.sh --coverage`)**:
   - Generates per-file region, function, and line coverage via `rustc -C instrument-coverage` + `llvm-cov` to prevent untested feature branches from accumulating.

---

## 6. Past & Future Apple Silicon Compatibility Architecture (M1–M6+)

`macpow` is designed so existing chips (M1–M5 Base/Pro/Max/Ultra) are measured accurately and **unreleased future chips or macOS releases degrade gracefully on Day 1 without code changes**:

1. **Dynamic Device-Tree CPU Topology (`src/topology.rs`)**:
   - Reads logical CPU IDs, cluster IDs, and `cluster-type` bytes directly from `IODeviceTree:/cpus` and marketing tier names from `sysctl hw.perflevelN.name`.
   - Ranks past and future core families monotonically (`L` Low-power island `< E` Efficiency `< M` Middle/Performance `< P` Performance/Super `< S` explicit Super `< U`/`X` Ultra/Extreme) so the fastest tier on any 2-tier or 3-tier SoC maps automatically to the top bucket regardless of kernel CPU numbering order. A cluster is never split between the buckets: the M6's `M` cores share a cluster with its `P` cores and join them in the top one.
2. **Multi-Die & Multi-Dialect `IOReport` / `PMP` Parsers (`src/ioreport.rs`)**:
   - Strips `DIE_N_` prefixes generically across both CPU core channels and SoC block channels (`GPU Energy`, `ANE`, `DRAM`, `DCS`, `ISP`, `DISP`), supporting 1-die, 2-die Ultra, and 4-die (`PMP0..PMP3`) layouts.
   - Recognizes `{L,E,M,P,S,U,X}CPU` and `{L,E,M,P,S,U,X}ACC` across all Apple channel naming dialects seen so far (digit suffix, `cluster_core`, `_CPU` / `_N`, and the M6's complex-prefixed `PACC0_MCPU2`).
   - Reads the DVFS tables from the device tree's `pmgr` node, or `pmgr-child` on M6.
   - Supports 2nm/1.4nm DVFS voltage scaling (`200–1900 mV`) and boost frequencies up to `6.0 GHz`.
3. **Day-1 Fallback Chain Under `Energy Model` Gating (`src/clpc.rs` + `SocEstimator`)**:
   - **macOS ≤ 26**: `IOReport` `Energy Model` counters are live on every M-series chip with zero static tables.
   - **macOS 27+ (listed SoC in `src/clpc.rs`)**: Direct unguarded `AppleCLPC` cumulative energy counters (`CPU`, `GPU`, `ANE`, `DRAM`, `DCS`, `Package`, plus per-cluster arrays where verified).
   - **Day-1 Unlisted Future SoC (e.g. M5 Ultra / M6 Pro) or macOS 28+**: `clpc::energy_reports` refuses to guess unverified report IDs (`probe_clpc` additionally validates element counts on every subscription). `SocEstimator` automatically switches to **legend-advertised `PMP` watt-bucket histograms** (`≈` CPU cluster & V²·f core watts) + **unguarded `AGX` `GPU Energy`** + **`SMC` `PSTR`/rail shunts**, while `Metrics::vrm_loss_w` suppresses VRM-loss subtraction whenever `rails_unavailable` is set so unmeasured `DRAM`/`ANE`/`Fabric` watts are never misattributed as VRM heat loss.
4. **Scalable SMC Discovery (`src/smc.rs` & `src/ui/temp_map.rs`)**:
   - Dynamic `#KEY` enumeration up to `32,768` keys (8× M5 Max's `3,864` keys) and base-62 die-bank temperature mapping across 1, 2, and 4 dies (`'0'..'4'`, `'5'..'9'`, `'A'..'E'`, `'F'..'J'`).

