# macpow

[![CI](https://github.com/k06a/macpow/actions/workflows/ci.yml/badge.svg)](https://github.com/k06a/macpow/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/macpow)](https://crates.io/crates/macpow)
[![Homebrew](https://img.shields.io/homebrew/v/macpow?logo=homebrew)](https://formulae.brew.sh/formula/macpow)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Apple%20Silicon-black?logo=apple)](https://github.com/k06a/macpow)

Real-time hardware power, thermal, and process-energy monitor for Apple Silicon Macs (M1–M6+), running entirely in userspace without `sudo`.

<p align="center">
  <img src="./screenshot.png" width="88%" alt="macpow hardware and software power tree">
</p>
<p align="center">
  <img src="./screenshots/tab-memory.png" width="49%" alt="Software Memory tab with ΔRAM/s and Used RAM chart">
  <img src="./screenshots/tab-disk.png" width="49%" alt="Software Disk tab with compact throughput chart">
</p>
<p align="center">
  <img src="./screenshots/tab-network.png" width="49%" alt="Software Network tab with per-domain traffic breakdown">
  <img src="./screenshots/tab-wakeups.png" width="49%" alt="Software Wakeups tab">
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

**Requirements:** Apple Silicon Mac (M1–M6, any variant), macOS 12+ (Monterey or later), Rust 1.88+ when building from source.

### CLI Modes

```bash
macpow                    # Interactive TUI (default 250 ms sampling)
macpow --interval 500     # Base sampling period in ms (100..=60000)
macpow --json             # Compact JSON Lines stream: one snapshot per line
macpow --json | jq .      # Pretty-printed live stream
macpow --json --count 20  # Twenty snapshots, then exit 0 (for scripts)
macpow --no-dns           # TUI without DNS queries: remote hosts by address
macpow run -- make test   # Run a command and report the energy it used
macpow --report           # Diagnostics: write both dumps below, anonymized, into ./<model>-<chip>-macOS-<version>/
macpow --dump             # Diagnostics: dump subscribed IOReport channels, DVFS tables, topology
macpow --dump-smc         # Diagnostics: dump all SMC keys, types, decoded values, and raw bytes
```

`--json` flushes each record as a single line as soon as it is sampled, exits cleanly with status `0` on `SIGPIPE` (`macpow --json | head -1`), and terminates immediately on `SIGINT`. With `--count N` it ends by itself after `N` lines.

### Energy of One Command

`macpow run -- <command>` runs the command with your terminal, and when it ends prints to stderr what it and its child processes used. Its exit status is the command's.

```text
$ macpow run -- python3 burn.py
macpow: python3 burn.py: 4.08 s, exit status 0
  energy  ≈ 7.19 J  (≈ 1.76 W average)
    CPU   ≈ 7.19 J  (Super 5.21 J, Performance 1.98 J)
    GPU   ≈ 0 mJ
    DRAM  ≈ 1 mJ
    SSD   ≈ 0 mJ
  seen    1 process and all of the command's 3.52 s of CPU time
  whole Mac in that time: 111.7 J  (27.36 W average)
```

The numbers are the per-process attribution of the `Power¹` tab, added up over the command's process tree, so they are estimates (`≈`): measured CPU, GPU, DRAM and SSD power divided among processes by the kernel's per-process counters. What limits them:

- **Processes are seen every 100 ms.** What a process used after the last scan that saw it is not seen, and a process that starts and ends between two scans is not seen at all. The kernel knows the exact CPU time of the command and the children it waited for, so the `seen` line says how much of it was caught, and the CPU energy is scaled up for the rest at the same joules per CPU second. A build that starts hundreds of short compiler processes can be seen to a fifth only; the scaled figure is then a rough one.
- **A command that ends within a scan period is not measured**, and macpow says so instead of printing a number.
- **Start-up.** The command starts once the sensors have their first readings: about a second after `macpow run` itself, longer on a busy machine.
- **macpow's own work** (about a fifth of one core on an M5 Max with 1,450 processes) is in the `whole Mac` figure, not in the command's.

---

## Reading the Interface

### Screen Structure

The TUI separates energy supply, hardware dissipation, and software demand into distinct sections so numbers are never summed across incompatible layers:

- **Supply & Battery (top)** — sticky `Power Supply` section header with negotiated adapter wattage/voltage/current, expandable USB-PD profiles (`5V`–`20V`), and the battery's charge or drain rate, `%` charge, health, cycle count, and temperature. The sign follows the direction of the battery's current, not whether an adapter is attached: `+W` with the energy charged in the session while it charges, `-W` with the energy drained while it discharges, which it also does on a charger that is weaker than the load (`discharging on power`). On battery the power follows the system total (`≈`), as the gauge itself publishes a new reading only every 17 to 60 s.
- **Hardware Power Tree (middle)** — sticky `Hardware` section header with `%` share to the right of `Energy` (`100% = SMC PSTR`), organized into `SoC` (`CPU`, `GPU`, `ANE`, `DRAM` with `used/total GB`, `Media`, `ISP`, `Fabric`), `VRM / PMIC` conversion losses & inductor temps, `Display`, `Storage (SSD)` (dual NAND banks + Read/Write), `Connectivity & Ports` (`Wi-Fi`, consolidated `Bluetooth` with accessory batteries, `Ethernet`, `USB`, `5V System Rail`, `Thunderbolt/PCIe`), `Cooling, Audio & Input` (`Fans`, `Audio`, `Keyboard`, `Trackpad / Palmrest`), and `Rest of System`.
- **Software (bottom of tree)** — sticky `Software [ Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ ]` tab bar (navigable via `Tab`/`Shift+Tab`, `m`, `1`–`5`, `Left`/`Right` on the bar, or mouse clicks) with dynamic column headers (`Power`/`Energy`, `ΔRAM/s`/`Used RAM`, `Disk/s`/`Disk Tot`, `Net/s`/`Net Tot`, `Wake/s`/`Wake Tot`). Groups causal `ppid` process trees and multi-window workspaces by default (`g` toggles flat `PID`s), marks desktop-window owners with `❐` (`w` focuses the window), highlights the active `macpow` instance in bold white, and scopes expanded process sub-rows strictly to the active tab—including calibrated per-process **power attribution** (`≈`, broken down across `P/Super-CPU`, `E/Perf-CPU`, `GPU (Metal)`, `DRAM (Memory)`, `Storage (SSD)`, plus `Kernel & root daemons`), **Used RAM** history in `Memory²`, and **per-domain `⇄ <host>` Download/Upload** breakdown in `Net⁴`.
- **Temporal History & Multi-Axis Inspector (right column & bottom pane)** — terminals of 99 columns and more show a 1-row inline sparkline per resource (the column grows with the terminal, up to 60 cells); the bottom pane (resizable by dragging `⇕`) renders full bar charts for the cursor's row and any pinned rows (`Space`), with a contextual **Inspector strip** on the chart's lower border summarizing all dimensions of the focused object at once.

### Epistemic Notation: Measurements vs. Models

Not every subsystem or process on macOS exposes an isolated hardware wattmeter. Rather than presenting modeled figures as exact readings—or reporting `0 W` when a sensor is gated—every value carries its provenance in its notation:

| Notation | Meaning |
|----------|---------|
| `0.123 W` / `1.250 Wh` | **Direct measurement** — hardware energy counter or SMC power rail |
| `≈0.123 W` / `≈1.250 Wh` | **Physical / proportional model** — derived from rail calibration, utilization, PWM duty, RPM³, or residency (including all per-process power attributions) |
| `≤0.123 W` / `≤1.250 Wh` | **Upper bound** — USB bus descriptor allocation (`bMaxPower`) without port telemetry. Shown on its row only: a bound is not counted into `Connectivity & Ports` and not taken out of `Rest of System` |
| `n/a` | **Unavailable** — nothing measures the value here: a counter the OS gates without a fallback rail, CPU power without a live source, the VRM loss while SoC rails are missing, a virtual machine |
| `37°C` / `~37°C` | **Fresh** vs. **cached** temperature: the last valid reading stands in for up to 10 s when the SMC cannot be read. A range (`~51–58°C`) is marked when any of its sensors is cached |
| `❐` | Process or app owns a desktop window (`w` focuses / reopens it) |
| `[no-sleep]` | Process holds a macOS `PreventUserIdleSystemSleep` or `PreventUserIdleDisplaySleep` assertion |
| `pending…` | Source is still completing its first sample or asynchronous key discovery |
| `[dead]` | Process exited within the last 30 s; `0 mW` current draw, session totals preserved |
| `N sys hidden` | Processes owned by root/system UIDs unreadable without `sudo` (`EPERM` on `proc_pid_rusage`) |

Power intensity uses a shared thermal scale across hardware and software rows: **green** (`< 1 W`), **yellow** (`1–5 W`), **orange** (`5–10 W`), **red** (`≥ 10 W`).

### Controls

| Key | Action |
|-----|--------|
| `?` / `F1` | Help on the selected row. Left: all that is known about it (for a process or a group: power and energy by component, memory, disk, network, wakeups). Right: how each of those numbers is made, then the signs, the columns and the keys. `Up`/`Down` move to another row, `PgUp`/`PgDn` scroll |
| `Up` / `Down` / `j` / `k` | Move cursor (`PgUp`/`PgDn` by 10 rows, `Home`/`End` to bounds) |
| `Left` / `h` | Collapse current node / jump to parent (or previous tab on `Software` bar) |
| `Right` / `l` / `Enter` | Expand current node / jump to first child (or next tab on `Software` bar) |
| `+` / `=` · `-` | Expand all · Collapse all subtrees |
| `Space` | Pin or unpin the selected row's chart in the bottom pane (mode-aware) |
| `u` | Unpin the chart that was pinned last (also when its row is no longer in the tree) |
| `Tab` / `Shift+Tab` / `m` / `1`–`5` | Switch `Software` tab: `1:Power` · `2:Memory` · `3:Disk` · `4:Net` · `5:Wakeups` |
| `s` | Cycle `Software` sort order within the active tab: `total`/`used` → `rate`/`delta` → `name` (`A–Z`) |
| `g` | Toggle `Software` grouping: causal process trees (`ppid`) vs. flat `PID`s |
| `z` | Toggle Quiet mode: hide hardware rows drawing less than about `10 mW`, and processes that are idle in the active tab (at most `1 mW` in `Power`) or have exited. An app's totals still cover its hidden processes |
| `/` | Live filter `Software` by process/app name, workspace/tag, or `PID` (`Enter` keep, `Esc` clear) |
| `w` | Focus / reopen desktop window of the selected `❐` app or process |
| `p` | Pause / resume live screen updates (monotonic counters keep running in background) |
| `y` | Copy structured Markdown session report to the macOS clipboard (`pbcopy`) |
| `x` | Send `SIGTERM` to the selected live process (with `[y]` confirmation prompt). Not while paused; nothing is sent if the process has exited by the time of the confirmation, even if its PID is in use again |
| `a` | Cycle time-weighted SMA smoothing window: `0s` / `5s` / `10s` |
| `i` | Cycle UI redraw period: `1x` / `2x` / `4x` / `8x` of `--interval` |
| `r` | Start the session over: cumulative totals, the elapsed timer and the charts (while paused: from the latest sample, not the frozen one) |
| Mouse | Click tab to switch mode; click row to select; click `▸`/`▾` (or double-click) to fold/unfold; drag `⇕` to resize chart |
| `q` / `Esc` / `Ctrl+C` | Close active overlay/filter, or restore terminal state and quit |

Keyboard shortcuts are case-insensitive. On a Latin layout (ABC, Dvorak, AZERTY, QWERTZ, …) a shortcut is the character it is named after, wherever the layout puts it: `q` quits, and `1`–`5` are the digits as typed (on AZERTY: with Shift, or use `Tab` / `m`). On a layout of another script (Cyrillic, Hebrew, Arabic, Greek, …), where no key types `q`, shortcuts are the keys at their ANSI positions, looked up in the active layout via Carbon `TISCopyCurrentKeyboardLayoutInputSource` + `UCKeyTranslate`.

---

## Architecture & Telemetry Model

See [`ARCHITECTURE.md`](./ARCHITECTURE.md) for the full engineering constitution, module layering, `#![forbid(unsafe_code)]` quarantine boundaries, memory/CPU/network/disk budgets, and mandatory pre-release verification pipeline (`./scripts/release-check.sh`).

### Decoupled Sampling and Rendering

Each data source runs on an independent thread at `--interval`, integrating monotonic energy (`Wh`) and byte counters at the source's native cadence. Slow subprocess-backed enrichments run on bounded schedules so they do not perturb CPU idle residency:

- per-process network byte counters (`nettop`): every `2 s`;
- Bluetooth accessory batteries (`pmset -g accps`): every `10 s`;
- Wi-Fi SSID fallback (`ipconfig getsummary`, `--json` mode only): every `30 s`.

In TUI mode, data ingestion (`--interval`) is decoupled from screen redraws (`i` key, `1x`–`8x`), and redraws are dirty-driven: stretching the UI refresh interval or hovering the mouse never aliases `Wh` integration, `TimeSma` windows, or sparkline time scales, and TUI-specific `SamplerOptions` skip sensors and subprocesses that are only meaningful in `--json`.

### Network Names and DNS

`macpow` has no telemetry and contacts no server of its own. One feature does send queries off the machine: to label the per-host rows of the `Net⁴` tab, the TUI asks the system resolver for

- the name of each **public** remote address a process is connected to (reverse lookup);
- the address of each host name found on a process command line (URLs, `--host`-style flags, `user@host`, the host argument of `ssh` / `scp` / `sftp`).

The DNS resolver your system is configured with therefore sees those addresses and names. Private, link-local and loopback addresses are never looked up; they are named from `/etc/hosts`, `~/.ssh/config` and command-line hints, or shown by address. `--json` makes no lookups at all: its output has no per-host breakdown.

`macpow --no-dns` sends none of these queries. Hosts are then named only from what is on the machine (`/etc/hosts`, the addresses in `~/.ssh/config`, and a built-in table of well-known networks such as Apple, GitHub and the public DNS services); every other public address is shown as the address.

### Subsystem Sources

| Domain | macOS Interface | Method & Provenance |
|--------|-----------------|---------------------|
| **SoC rails** (CPU, GPU, ANE, DRAM, SLC, Media, ISP, Fabric) | `IOReport` (`Energy Model` / `AppleCLPC` / `PMP`) | Direct energy deltas (`mJ`/`µJ`/`nJ`); see [macOS 27 adaptation](#macos-27-energy-model-gate--fallback) |
| **CPU & GPU frequencies** | `IOReport` (`CPU/GPU Stats`) + `pmgr`/`sgx` DVFS tables | Residency-weighted real `MHz` from device-tree operating points (`sgx` `perf-states` for GPU) |
| **CPU & GPU utilization** | Mach `host_processor_info` + `IOAccelerator` | Per-logical-CPU tick deltas mapped via `IODeviceTree:/cpus`; GPU device/renderer/tiler % with read-collision bridging |
| **Memory** | Mach `host_statistics64` | `(internal − purgeable + wired + compressor) × page_size` — matches Activity Monitor's *Memory Used* |
| **System, Adapter, Backlight, Wi-Fi rails** | `AppleSMC` (`PSTR`, `PDTR`, `PBwo`/`PDBR`/`PBLR`, `wiPm`, `PUSB`) | Direct SMC power-rail readings (`flt`, `ioft`, `sp78`) |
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

A sensor that reads zero, a sensor this Mac does not have and a sensor not read yet all appear as `0.0` (or an empty list). The object `sources` tells them apart for the fields where that matters: `soc`, `sys_power_w`, `backlight_power_w`, `adapter_power_w`, `wifi_power_w`, `usb_power_smc_w`, `fans`, `temperatures`, `display`, `keyboard`, `audio`. Each is `"ok"` (a reading, also when it is zero or empty), `"pending"` (not read yet; the first lines of a stream are written while the sources start) or `"absent"` (no such source on this Mac, or it cannot be opened).

### Silicon Topology & Multi-Die Normalization

- **CPU tiers** — labeled from `hw.perflevelN.name` (`E-Cores` / `P-Cores` on M1–M4 and base M5; `P-Cores` / `S-Cores` for Performance / Super on M5 Pro/Max; `E-Cores` / `P+S-Cores` on M6, whose Performance and Super cores share one cluster and one power reading) and matched to Mach logical CPUs via `IODeviceTree:/cpus`, independent of chip-specific core ordering.
- **Channel naming** — `strip_die_prefix` normalizes Ultra multi-die prefixes (`DIE_0_`, `DIE_1_`) and `starts_with` matches per-die block suffixes (`ISP0_0`, `DRAM0_1`), keeping parsers forward-compatible with new Apple Silicon variants.

---

## Diagnostics, Development & Release Invariants

### Reporting New Hardware

If temperatures, rails, or clusters look incomplete on a new Mac variant, attach the following diagnostics to an issue:

```bash
macpow --report                                # ./<model>-<chip>-macOS-<version>/ioreport.txt and smc.txt
macpow --json --count 60 > metrics.json        # 15 s of snapshots
```

`--report` writes what `--dump` and `--dump-smc` print, and all three are anonymous by default. The SMC holds serial numbers (battery, attached charger) and other values that tell one Mac from another, so the bytes of a key are printed as `xx` if the key is known to hold such a value, if this Mac's serial number, hardware UUID, battery serial number or a MAC address is found in it, or if it is long enough for an identifier and nobody has looked at it yet. The last rule covers the new keys of a future chip. The finished text is searched once more, and nothing is written if an identifier is still there. `--dump-smc --unredacted` prints everything and is not for publishing. `metrics.json` names the processes that were running; `ioreport.txt` holds only channel names, counters and frequency tables.

[`dumps/`](./dumps) keeps the dumps of each machine macpow was checked on, one directory per machine. `./dumps/collect.sh` runs `macpow --report dumps` and then checks the result a second time, by other means; see [`dumps/README.md`](./dumps/README.md). Dumps of a chip that is not there yet are welcome as a pull request.

### Verification & Toolchain Invariants

- **Pinned toolchain & lints** — `rust-toolchain.toml` pins the exact Rust compiler used in CI, and `[lints.clippy]` in `Cargo.toml` defines all FFI/Objective-C lint allowances so `cargo clippy` behaves identically in editors, locally, and in CI.
- **Supply-chain cooldown** — no dependency (Rust toolchain, crate, or GitHub Action) is adopted until at least 7 days after publication, enforced both at resolution time (`.cargo/config.toml`) and against `Cargo.lock` in CI (`.github/scripts/lock-age.py`).

Before opening a pull request or cutting a release, run the whole pipeline on an Apple Silicon Mac:

```bash
./scripts/release-check.sh
```

The script is the one definition of the pipeline (dependency age, formatting, lints, the library-only build, all tests including the hardware ones, the release profile gates, the benchmarks and the package check). GitHub Actions runs the same steps except what a hosted virtual machine cannot: there the tests are limited to `cargo test --locked --lib --bins --test cf_utils --test cli`, and of the two benchmarks only `ui_and_pipeline` runs. So a change to how IOReport, the SMC, the battery or the display are read is only verified by running the script locally.

### Release Flow

1. Update `version` in `Cargo.toml` and run `cargo check` to sync `Cargo.lock`.
2. Commit tracked files (`git commit -am "Bump version to X.Y.Z"`), verify `cargo publish --dry-run`, tag `vX.Y.Z`, and push with `--tags` (GitHub Actions builds the clean `aarch64-apple-darwin` release tarball, SHA-256, and provenance attestation).
3. Once tag CI succeeds, run `cargo publish` and bump the formula/feedstock (`brew bump-formula-pr macpow` for `homebrew-core` and `conda-forge/macpow-feedstock`).

## License

[MIT](LICENSE)
