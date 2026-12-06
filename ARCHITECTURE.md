# `macpow` — Architecture & Engineering Constitution

This document defines the architecture, epistemic telemetry model, memory/CPU/I/O invariants, `unsafe` quarantine boundaries, and mandatory pre-release quality gates of `macpow`.

---

## 1. Core Engineering Policies

### 1.1 Zero Legacy Code & Zero Tech Debt
- **Single Source of Truth**: Every domain concept, cumulative integration rule, and UI state flag has exactly one canonical implementation. Superseded code paths, compatibility shims (such as old module aliases or unused CSV parser dialects), dead helpers, and `#[allow(dead_code)]` / `#[allow(clippy::...)]` suppressions are deleted immediately rather than kept "just in case".
- **Single Compilation Unit**: Both the core telemetry library and the `cli`-gated TUI modules (`app`, `ui::*`) live in `libmacpow` (`src/lib.rs`), while `src/main.rs` contains only CLI argument dispatch, terminal lifecycle guards (`TuiMode`), signal handling, and the `FastTtyBackend` event loop. Nothing is compiled twice.
- **Locked Lint & Dependency Policy**: `[lints.clippy]` in `Cargo.toml` applies identically in editors, local builds, and CI (`cargo clippy --all-targets --locked -- -D warnings`). Every dependency version in `Cargo.lock` must pass a 7-day supply-chain cooldown check (`.github/scripts/lock-age.py`).

### 1.2 Strict `unsafe` Quarantine (`#![forbid(unsafe_code)]`)
`unsafe` is permitted **strictly and exclusively** at direct OS C / Objective-C FFI boundaries where macOS kernel or framework APIs (`IOKit`, `IOReport`, `CoreFoundation`, `CoreGraphics`, `CoreWLAN`, `SkyLight`, `Carbon`, `libproc`, POSIX TTY `poll`/`ioctl`/`sigaction`) expose no safe Rust interface.

1. **Compiler-Enforced Pure Safe Layer (`#![forbid(unsafe_code)]`)**:
   - `src/types.rs` (all telemetry data structures and Kirchhoff helpers)
   - `src/sma.rs` (time-weighted sliding window estimator)
   - `src/clpc.rs` (AppleCLPC report ID tables and lookup logic)
   - `src/app.rs` (interactive state machine, navigation, selection persistence, session reports)
   - `src/ui/*` (`mod.rs`, `format.rs`, `state.rs`, `temp_map.rs`, `tree.rs`, `render.rs` — the entire 9,500+ line UI, history buffer, tree builder, and frame renderer)
   - `benches/ui_and_pipeline.rs` (deterministic benchmark suite)
2. **Quarantined FFI Boundary Rules**:
   - Never use `unsafe` for slice indexing (`get_unchecked`), UTF-8 conversion (`from_utf8_unchecked`), pointer-to-slice casts replaceable by safe iteration, or redundant `unsafe impl Send`/`Sync` when fields are already auto-`Send`.
   - Every `unsafe` block in the FFI layer (`cf_utils`, `iokit_ffi`, `ioreport`, `smc`, `battery`, `topology`, `peripherals`, `io_counters`, `metrics`, `process_power`, `process_utils`, `main`) must wrap the smallest possible FFI surface, validate null/length/type-ID returns (`CFGetTypeID`) before dereferencing, release owned CoreFoundation/IOKit handles (`CFRelease` / `IOObjectRelease`) on all paths, and document its preconditions.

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
│  Layer 2: Asynchronous Lock-Free Snapshot Aggregator (`src/metrics.rs`)    │
│  • Independent periodic sampler threads per hardware/OS source             │
│  • Monotonic `CumulativeTotals` integrated at native source cadence        │
│  • `Arc<Vec<ProcessPower>>` O(1) snapshot handoff to UI / `--json`         │
├────────────────────────────────────────────────────────────────────────────┤
│  Layer 1: macOS Kernel & Hardware FFI Adapters                             │
│  • `ioreport.rs` + `clpc.rs`: `IOReport` Energy Model, CLPC, PMP DVFS      │
│  • `smc.rs`: `AppleSMC` `PSTR`/`PDTR`/VRM/SSD/5V rails, fans, thermals     │
│  • `battery.rs`: `AppleSmartBattery` + USB-PD PDO negotiation & port draw  │
│  • `process_power.rs`: `proc_pid_rusage` v6, `AGXDeviceUserClient` GPU     │
│    ns, causal `ppid`/responsibility trees, `CGWindow` & `PROCARGS2`        │
│  • `io_counters.rs`: `IFDATA64`, `IOBlockStorageDriver`, `nettop` `-J`,    │
│    250 ms `PROC_PIDFDSOCKETINFO` scanner, bounded PTR/hint `DnsResolver`   │
│  • `peripherals.rs` & `topology.rs`: CoreWLAN, Bluetooth, USB, `arm-io`    │
└────────────────────────────────────────────────────────────────────────────┘
```

---

## 3. Epistemic Telemetry & Kirchhoff Conservation Contract

`macpow` never conflates direct physical rail readings with modeled or attributed quantities. Every power (`W` / `mW`) and energy (`Wh` / `mWh`) figure across tree rows, bottom chart titles (`SessionState::prefix_by_key`), contextual Inspector strips, and clipboard session reports (`y`) carries explicit provenance (`PowerPrefix`):

| Prefix | Enum Variant | Physical / Epistemic Meaning | Examples |
|--------|--------------|------------------------------|----------|
| *(none)* | `PowerPrefix::Exact` | Direct hardware accumulator or SMC power shunt | `SMC PSTR` (`system`), `PDTR` (`adapter`), `AppleSmartBattery` (`V × I`), `CLPC`/`IOReport` SoC rails, `VRM` (`vrm_in − soc_total`), SMC-measured `SSD`/`Display`/`Fans` |
| `≈` | `PowerPrefix::Estimated` | Physical model or proportional software attribution | Per-core DVFS/PMP weights (`≈0.344 W`), `Rest of System` (`PSTR − accounted`), PWM/RPM³ models when SMC rail is absent, and **all `Software` power & energy rows** (`All Processes`, app groups, subfolders, single PIDs, and per-process `CPU`/`GPU`/`DRAM`/`SSD` shares) |
| `≤` | `PowerPrefix::MaxBound` | Bus descriptor upper bound without live port telemetry | USB `bMaxPower` (`5V × mA`) when per-port SMC shunts are unavailable |
| `n/a` | Unavailable | OS gates counter and no physical fallback rail exists | Gated rail on unsupported chip/VM |

### Kirchhoff Energy Balance (`vrm_input_wh`)
Because SMC (`vrm_input_w`) and `IOReport` (`soc.total_w`) sample on separate threads, integrating `max(0, vrm_input_w - soc.total_w)` sample-by-sample would introduce positive phase-lag rectification bias and over-account VRM loss energy. Instead, `metrics.rs` integrates raw `vrm_input_wh` once `soc` is live, and `SessionState::vrm_loss_wh` computes:
\[E_{\text{VRM\_loss}} = \max\!\bigl(0,\ \Delta E_{\text{VRM\_in}} - \Delta E_{\text{SoC\_all}}\bigr)\]
ensuring `SoC + VRM + Display + Storage + Connectivity + Cooling + Rest of System` conserves total `SMC PSTR` energy (`100%`) without rectification drift.

---

## 4. Performance & Resource Budgets

Every release must satisfy strict quantitative budgets in `--release` builds:

1. **Memory Footprint & Zero-Leak Guarantee**:
   - **Budget**: `ri_phys_footprint <= 64 MiB` (typical `12–18 MiB`), post-warmup stress growth `<= 6 MiB`.
   - **Mechanisms**:
     - `SessionState` recycles `&'static str` series keys through bounded free-lists (`free_proc_slots`, `free_group_slots`, `free_sub_slots`, `free_endpoint_slots`) upon process exit or 64-tick sweep.
     - `HistoryBuf::Uniform { val, len }` stores constant series (such as idle process RAM) inline in **0 heap bytes**; `HistoryBuf::Ring` is capped dynamically to `max_screen_chart_cols()` (`240..=512`) and evicted automatically when unpinned series decay to zero.
2. **CPU Utilization**:
   - **Budget**: Steady-state TUI monitoring (`--interval 250`) `<= 30%` of one core (`~2–6%` typical on M-series).
   - **Mechanisms**: `Arc<Vec<ProcessPower>>` zero-copy snapshot sharing; `PROC_PIDFDSOCKETINFO` scans restricted to active/networked user PIDs while skipping idle system worker pools; cached `PROCARGS2` / `CGWindow` lookups; 500 ms sparse history recording for collapsed background rows.
3. **Network & File-Descriptor Hygiene**:
   - **Budget**: **`0` outbound TCP (`SOCK_STREAM`) sockets** (`macpow` is 100% local and never phones home); `open_fds <= 64`; bounded background reverse-DNS worker queue (`DnsResolver`, max 512 queued IPs, 4,096 LRU cache entries, skipping unresolved RFC1918 LAN IPs without local mDNS hints).
4. **Disk Hygiene**:
   - **Budget**: **`0` bytes written to disk** (`Δri_diskio_byteswritten == 0`) during TUI operation.
5. **Interactive Responsiveness**:
   - **Budget**: Key scroll `p95 <= 2.5 ms`, mouse-wheel + full ANSI serialization `p95 <= 4.0 ms` (`> 250 FPS`), row click `p95 <= 3.5 ms`, mode tab switch `p95 <= 8.0 ms`, live PTY round-trip `p95 <= 25 ms`.

---

## 5. Mandatory Release Verification Suite

Every change and every tagged release (`v*`) must pass the full verification pipeline (`./scripts/release-check.sh` locally and `.github/workflows/ci.yml` in GitHub Actions):

1. **Formatting & Lints**:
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
   - Ranks past and future core families monotonically (`L` Low-power island `< E` Efficiency `< M` Middle/Performance `< P` Performance/Super `< S` explicit Super `< U`/`X` Ultra/Extreme) so the fastest tier on any 2-tier or 3-tier SoC maps automatically to the top bucket regardless of kernel CPU numbering order.
2. **Multi-Die & Multi-Dialect `IOReport` / `PMP` Parsers (`src/ioreport.rs`)**:
   - Strips `DIE_N_` prefixes generically across both CPU core channels and SoC block channels (`GPU Energy`, `ANE`, `DRAM`, `DCS`, `ISP`, `DISP`), supporting 1-die, 2-die Ultra, and 4-die (`PMP0..PMP3`) layouts.
   - Recognizes `{L,E,M,P,S,U,X}CPU` and `{L,E,M,P,S,U,X}ACC` across all three historical Apple channel naming dialects (digit suffix, `cluster_core`, and `_CPU` / `_N`).
   - Supports 2nm/1.4nm DVFS voltage scaling (`200–1900 mV`) and boost frequencies up to `6.0 GHz`.
3. **Day-1 Fallback Chain Under `Energy Model` Gating (`src/clpc.rs` + `SocEstimator`)**:
   - **macOS ≤ 26**: `IOReport` `Energy Model` counters are live on every M-series chip with zero static tables.
   - **macOS 27+ (listed SoC in `src/clpc.rs`)**: Direct unguarded `AppleCLPC` cumulative energy counters (`CPU`, `GPU`, `ANE`, `DRAM`, `DCS`, `Package`, plus per-cluster arrays where verified).
   - **Day-1 Unlisted Future SoC (e.g. M5 Ultra / M6) or macOS 28+**: `clpc::energy_reports` refuses to guess unverified report IDs (`probe_clpc` additionally validates element counts on every subscription). `SocEstimator` automatically switches to **legend-advertised `PMP` watt-bucket histograms** (`≈` CPU cluster & V²·f core watts) + **unguarded `AGX` `GPU Energy`** + **`SMC` `PSTR`/rail shunts**, while `Metrics::vrm_loss_w` suppresses VRM-loss subtraction whenever `rails_unavailable` is set so unmeasured `DRAM`/`ANE`/`Fabric` watts are never misattributed as VRM heat loss.
4. **Scalable SMC Discovery (`src/smc.rs` & `src/ui/temp_map.rs`)**:
   - Dynamic `#KEY` enumeration up to `32,768` keys (8× M5 Max's `3,864` keys) and base-62 die-bank temperature mapping across 1, 2, and 4 dies (`'0'..'4'`, `'5'..'9'`, `'A'..'E'`, `'F'..'J'`).

