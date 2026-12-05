# macpow

[![CI](https://github.com/k06a/macpow/actions/workflows/ci.yml/badge.svg)](https://github.com/k06a/macpow/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/macpow)](https://crates.io/crates/macpow)
[![Homebrew](https://img.shields.io/homebrew/v/macpow?logo=homebrew)](https://formulae.brew.sh/formula/macpow)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Apple%20Silicon-black?logo=apple)](https://github.com/k06a/macpow)

Real-time hardware power, thermal, and process-energy monitor for Apple Silicon Macs (M1–M5+), running entirely in userspace without `sudo`.

<p align="center">
  <img src="./screenshot.png" width="75%" alt="macpow screenshot">
</p>

## System Overview

Power on an Apple Silicon Mac flows through three coupled layers:

1. **Supply and storage** — wall adapter negotiation (`PDTR` / SmartBattery) and battery charge or discharge (`V × I`, state of charge, remaining runtime).
2. **Physical subsystems** — total board draw (`SMC PSTR`) partitioned across the SoC (CPU clusters and cores, GPU, ANE, DRAM, media, ISP, fabric), storage, display, keyboard, audio, cooling, peripheral buses, and unattributed board/VRM overhead.
3. **Software attribution** — per-process CPU energy (`proc_pid_rusage`), physical memory footprint, disk I/O, and network traffic driving the hardware below.

**macpow** reads these layers directly from macOS kernel and firmware interfaces (`IOReport`, `AppleCLPC`, `SMC`, `IORegistry`, `Mach`, `CoreAudio`, `CoreWLAN`) and projects them into two synchronized interfaces:

- an **interactive terminal tree** with cumulative session accounting (`Wh`) and inline/pinned temporal charts;
- a **JSON Lines telemetry stream** (`--json`) for scripts, benchmarks, and external dashboards.

---

## Install & Run

### Install

```bash
# Homebrew
brew install macpow

# Cargo (crates.io)
cargo install --locked macpow

# Pixi (conda-forge)
pixi global install macpow   # or run ephemerally: pixi exec macpow

# From source (rust-toolchain.toml selects the pinned compiler automatically)
git clone https://github.com/k06a/macpow.git
cd macpow
cargo build --release --locked
./target/release/macpow
```

**Requirements:** Apple Silicon Mac (M1–M5, any variant), macOS 12+ (Monterey or later), Rust 1.88+ when building from source.

### CLI Modes

```bash
macpow                    # Interactive TUI (default 250 ms sampling)
macpow --interval 500     # Base sampling period in ms (100..=60000)
macpow --json             # Compact JSON Lines stream: one snapshot per line
macpow --json | jq .      # Pretty-printed live stream
macpow --dump             # Diagnostics: dump subscribed IOReport channels, DVFS tables, topology
macpow --dump-smc         # Diagnostics: dump all SMC keys, types, decoded values, and raw bytes
```

`--json` flushes each record as a single line as soon as it is sampled, exits cleanly with status `0` on `SIGPIPE` (`macpow --json | head -1`), and terminates immediately on `SIGINT`.

---

## Reading the Interface

### Screen Structure

The TUI separates energy supply, hardware dissipation, and software demand into distinct sections so numbers are never summed across incompatible layers:

- **Supply & Battery (top)** — negotiated adapter wattage/voltage/current, net battery charge or drain rate (`+W` / `+Wh` when charging, `-W` / `-Wh` when discharging), health, cycle count, and connected Bluetooth accessory batteries.
- **Hardware Power Tree (middle)** — rooted at the machine's total system draw (`SMC PSTR`), with live `%` shares of system power on major subsystems (`SoC · 54%`, `Display · 28%`), VM memory pressure & swap activity on `DRAM`, thermal pressure indicators, and `Rest of System` accounting for unmodeled board/VRM overhead.
- **Software (bottom of tree)** — processes grouped into expandable application families by default (`g` toggles flat `PID`s), with live substring/PID search (`/`), `[no-sleep]` power-assertion badges, and physical RAM aligned in a dedicated `Mem` column (`used/total GB` on the header). Pressing `Tab` / `m` switches the telemetry projection across **Power** (`W` / `Wh`), **Disk I/O** (`B/s..MB/s` / bytes), **Network** (`B/s..MB/s` / bytes), and **Wakeups** (`idle wakeups/s` / count), while `s` cycles the sort order (`total`, `power`/`rate`, `mem`).
- **Temporal History & Multi-Axis Inspector (right column & bottom pane)** — wide terminals (> 96 cols) show a 1-row inline sparkline per resource; the bottom pane renders full bar charts for the cursor's row and any pinned rows (`Space`), with a contextual **Inspector strip** on the chart's lower border summarizing all dimensions of the focused object at once.

### Epistemic Notation: Measurements vs. Models

Not every subsystem on macOS exposes a hardware wattmeter. Rather than presenting modeled figures as exact readings—or reporting `0 W` when a sensor is gated—every value carries its provenance in its notation:

| Notation | Meaning |
|----------|---------|
| `0.123 W` / `1.250 Wh` | **Direct measurement** — hardware energy counter or SMC power rail |
| `≈0.123 W` / `≈1.250 Wh` | **Physical estimate** — derived from utilization, PWM duty, RPM³, or residency |
| `≤0.123 W` / `≤1.250 Wh` | **Upper bound** — USB bus descriptor allocation (`bMaxPower`) without port telemetry |
| `n/a` | **Unavailable** — OS gates the counter and no fallback rail exists on this chip |
| `37°C` / `~37°C` | **Fresh** vs. **cached** temperature (last valid reading retained across transient SMC read misses) |
| `[no-sleep]` | Process holds a macOS `PreventUserIdleSystemSleep` or `PreventUserIdleDisplaySleep` assertion |
| `pending…` | Source is still completing its first sample or asynchronous key discovery |
| `[dead]` | Process exited within the last 30 s; `0 mW` current draw, session totals preserved |
| `N sys hidden` | Processes owned by root/system UIDs unreadable without `sudo` (`EPERM` on `proc_pid_rusage`) |

Power intensity uses a shared thermal scale across hardware and software rows: **green** (`< 1 W`), **yellow** (`1–5 W`), **orange** (`5–10 W`), **red** (`≥ 10 W`).

### Controls

| Key | Action |
|-----|--------|
| `?` / `F1` | Open / close in-app controls & epistemic legend overlay |
| `Up` / `Down` / `j` / `k` | Move cursor (`PgUp`/`PgDn` by 10 rows, `Home`/`End` to bounds) |
| `Left` / `h` | Collapse current node, or jump to parent |
| `Right` / `l` / `Enter` | Expand current node, or jump to first child |
| `+` / `=` · `-` | Expand all · Collapse all subtrees |
| `Space` | Pin or unpin the selected row's chart in the bottom pane (mode-aware) |
| `Tab` / `Shift+Tab` / `m` | Cycle `Software` projection: `Power` → `Disk I/O` → `Network` → `Wakeups` |
| `s` | Cycle `Software` sort order within the active mode: `total` → `power`/`rate` → `mem` |
| `g` | Toggle `Software` grouping: expandable application families vs. flat `PID`s |
| `z` | Toggle Quiet mode (hide idle `< 10 mW` hardware rows and inactive processes) |
| `/` | Live filter `Software` by process/app name or `PID` (`Enter` keep, `Esc` clear) |
| `p` | Pause / resume live screen updates (monotonic counters keep running in background) |
| `y` | Copy structured Markdown session report to the macOS clipboard (`pbcopy`) |
| `x` | Send `SIGTERM` to the selected live process (with `[y]` confirmation prompt) |
| `a` | Cycle time-weighted SMA smoothing window: `0s` / `5s` / `10s` |
| `i` | Cycle UI redraw period: `1x` / `2x` / `4x` / `8x` of `--interval` |
| `r` | Reset session cumulative totals, elapsed timer, and temperature `min–max` bounds |
| Mouse | Click row to select; click `▸`/`▾` (or double-click) to fold/unfold; wheel to scroll |
| `q` / `Esc` / `Ctrl+C` | Close active overlay/filter, or restore terminal state and quit |

Keyboard shortcuts are case-insensitive and recognize physical key positions on standard Cyrillic (JCUKEN) layouts without switching input sources.

---

## Architecture & Telemetry Model

### Decoupled Sampling and Rendering

Each data source runs on an independent thread at `--interval`, integrating monotonic energy (`Wh`) and byte counters at the source's native cadence. Slow subprocess-backed enrichments run on bounded schedules so they do not perturb CPU idle residency:

- per-process network byte counters (`nettop`): every `2 s`;
- Bluetooth accessory batteries (`pmset -g accps`): every `10 s`;
- Wi-Fi SSID fallback (`ipconfig getsummary`, `--json` mode only): every `30 s`.

In TUI mode, data ingestion (`--interval`) is decoupled from screen redraws (`i` key, `1x`–`8x`), and redraws are dirty-driven: stretching the UI refresh interval or hovering the mouse never aliases `Wh` integration, `TimeSma` windows, or sparkline time scales, and TUI-specific `SamplerOptions` skip sensors and subprocesses that are only meaningful in `--json`.

### Subsystem Sources

| Domain | macOS Interface | Method & Provenance |
|--------|-----------------|---------------------|
| **SoC rails** (CPU, GPU, ANE, DRAM, SLC, Media, ISP, Fabric) | `IOReport` (`Energy Model` / `AppleCLPC` / `PMP`) | Direct energy deltas (`mJ`/`µJ`/`nJ`); see [macOS 27 adaptation](#macos-27-energy-model-gate--fallback) |
| **CPU & GPU frequencies** | `IOReport` (`CPU/GPU Stats`) + `pmgr`/`sgx` DVFS tables | Residency-weighted real `MHz` from device-tree operating points (`sgx` `perf-states` for GPU) |
| **CPU & GPU utilization** | Mach `host_processor_info` + `IOAccelerator` | Per-logical-CPU tick deltas mapped via `IODeviceTree:/cpus`; GPU device/renderer/tiler % with read-collision bridging |
| **Memory** | Mach `host_statistics64` | `(internal − purgeable + wired + compressor) × page_size` — matches Activity Monitor's *Memory Used* |
| **System, Adapter, Backlight, Wi-Fi rails** | `AppleSMC` (`PSTR`, `PDTR`, `PBwo`/`PDBR`, `wiPm`, `PUSB`) | Direct SMC power-rail readings (`flt`, `ioft`, `sp78`) |
| **Temperatures & Fans** | `AppleSMC` (`Te*`/`Tp*`/`Tg*`/`Ts*`/`Tm*`/`Ta*`/`TB*`/`TW*`, `F*Ac`) | Asynchronous key discovery; base-62 bank/triplet per-core mapping across single-die and Ultra chips; cubic fan model `(RPM / RPM_max)³ × 1 W` |
| **Battery & USB-C PD out** | `IORegistry` (`AppleSmartBattery` / `AppleSmartBatteryPack`) | `V × I` drain/charge; per-port `PowerOutDetails` fused with `PortControllerInfo` FET sourcing state |
| **Display luminance & HDR** | `DisplayServices`, `CoreDisplay`, `disp0` `IOMFB`, `IOReport` | `nits` = slider × active Reference Mode peak; `panel_nits` = live `IOMFBBrightnessLevel` (16.16 fixed-point); HDR boost via `DPB factor` |
| **Keyboard & Audio** | `AppleARMPWMDevice`, `CoreAudio`, `IOPMAssertions` | PWM duty reverse-mapped through calibration curve (`≤ 0.5 W`); audio DAC idle (`0.05 W`) + `volume² × 1 W` when active |
| **Storage & Network I/O** | `IOBlockStorageDriver`, `getifaddrs`, `SIOCGIFMEDIA`, `CoreWLAN` | Exact byte deltas (with 32-bit wrap vs. interface-recreation detection), link carrier verification, SSD I/O power model (`0.03–2.5 W`) |
| **Processes** | `proc_pid_rusage` (`v6` / `v4`), `nettop` | `ri_energy_nj` (CPU nanojoules), `ri_phys_footprint`, `ri_diskio_*`; PID-reuse safe via `(pid, ri_proc_start_abstime, ri_uuid)` |

### macOS 27: Energy Model Gate & Fallback

Starting in macOS 27, the kernel PMGR driver updates `IOReport` `Energy Model` accumulators only when the caller holds the private entitlement `com.apple.private.pmgr.nrg.reporting`. Unentitled processes—including `root`—see frozen counters punctuated by multi-minute catch-up spikes whenever an entitled daemon (`powermetrics`, `powerlogd`) samples. Only `GPU Energy` (published by the AGX driver) remains continuously live.

**macpow** detects frozen or spiking `Energy Model` counters at runtime and routes around the gate automatically:

| Metric | Source on macOS 27+ | Quality |
|--------|---------------------|---------|
| **CPU total, ANE, DRAM** | Un-gated `AppleCLPC` energy accumulators (`src/clpc.rs`, scalar IDs cross-referenced with [macmon](https://github.com/vladkens/macmon)) | Exact |
| **GPU** | `GPU Energy` from the AGX driver | Exact |
| **CPU clusters** | `AppleCLPC` per-cluster array where known (M5 Pro/Max); otherwise CPU total split by `PMP` watt histograms (M5 family) or DVFS activity | Exact / Estimate (`≈`) |
| **Per-core power** | Cluster power × learned core-vs-shared share (`≈ 0.61–0.75`) split by $V^2 \cdot f$-weighted active residency | Estimate (`≈`) |
| **Fabric + other SoC** | `DCS` + `(CLPC package total − separately measured rails)`, absorbing SLC, Media, ISP, and display-controller rails | Exact sum |

Validated on M5 Max (macOS 27.0.1) against entitled reference traces over 5–9 minute windows: CPU total, cluster totals, DRAM, and fabric agree within **0.1–1.4%**; loaded per-core estimates stay within **±5%** on most cores (up to 10–14% on one Super-cluster core). When running on an unknown CLPC driver or macOS release without `PMP` histograms, unmeasured rails degrade explicitly to `n/a` (`rails_unavailable` / `cpu_unavailable` in `--json`) rather than `0 W`.

`--json` preserves all field names and emits boolean provenance flags when active: `energy_model_gated`, `cores_estimated`, `clusters_estimated`, `cpu_estimated`, `cpu_unavailable`, `rails_merged`, `rails_unavailable`.

### Silicon Topology & Multi-Die Normalization

- **CPU tiers** — labeled from `hw.perflevelN.name` (`E-Cores` / `P-Cores` on M1–M4 and base M5; `P-Cores` / `S-Cores` for Performance / Super on M5 Pro/Max) and matched to Mach logical CPUs via `IODeviceTree:/cpus`, independent of chip-specific core ordering.
- **Channel naming** — `strip_die_prefix` normalizes Ultra multi-die prefixes (`DIE_0_`, `DIE_1_`) and `starts_with` matches per-die block suffixes (`ISP0_0`, `DRAM0_1`), keeping parsers forward-compatible with new Apple Silicon variants.

---

## Diagnostics, Development & Release Invariants

### Reporting New Hardware

If temperatures, rails, or clusters look incomplete on a new Mac variant, attach the following diagnostics to an issue:

```bash
macpow --dump > dump.txt                       # IOReport channels, DVFS tables, topology
macpow --dump-smc > smc.txt                    # SMC keys, types, decoded values
macpow --json > metrics.json                   # ~15 s of snapshots (Ctrl+C to stop)
system_profiler SPHardwareDataType | head -10  # Chip & model identifier
```

### Verification & Toolchain Invariants

- **Pinned toolchain & lints** — `rust-toolchain.toml` pins the exact Rust compiler used in CI, and `[lints.clippy]` in `Cargo.toml` defines all FFI/Objective-C lint allowances so `cargo clippy` behaves identically in editors, locally, and in CI.
- **Supply-chain cooldown** — no dependency (Rust toolchain, crate, or GitHub Action) is adopted until at least 7 days after publication, enforced both at resolution time (`.cargo/config.toml`) and against `Cargo.lock` in CI (`.github/scripts/lock-age.py`).

Before opening a pull request or cutting a release:

```bash
python3 -I .github/scripts/lock-age.py Cargo.lock 7
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo check --locked --no-default-features --lib
cargo test --locked -- --test-threads=1
cargo build --release --locked
cargo package --locked --allow-dirty
```

### Release Flow

1. Update `version` in `Cargo.toml` and run `cargo check` to sync `Cargo.lock`.
2. Commit tracked files (`git commit -am "Bump version to X.Y.Z"`), verify `cargo publish --dry-run`, tag `vX.Y.Z`, and push with `--tags` (GitHub Actions builds the clean `aarch64-apple-darwin` release tarball, SHA-256, and provenance attestation).
3. Once tag CI succeeds, run `cargo publish` and bump the formula/feedstock (`brew bump-formula-pr macpow` for `homebrew-core` and `conda-forge/macpow-feedstock`).

## License

[MIT](LICENSE)
