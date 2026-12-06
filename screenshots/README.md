# Capturing `macpow` Screenshots

All PNG screenshots in the repository (`screenshot.png` and `screenshots/tab-*.png`) are rendered directly from a live PTY session of `./target/release/macpow` via CoreText (`Menlo` 24 pt on `#101010` sRGB canvas, `136` columns wide), compressed lossily + losslessly via **TinyPNG + `zopflipng`**, and tracked in **Git LFS**.

## Mandatory Visual Rules

1. **Wait for the bottom chart to fill 100% end-to-end (`125/125` columns)!**
   - At the default `-i 250` ms sampling cadence, the bottom chart (`136 - 9 = 127` border columns, `125` interior plot bars) takes `125 × 0.25s = 31.25s` to fill completely.
   - Always warm up the live session for **at least `34 seconds`** before taking any snapshot so the bottom chart spans the full width (never the short width of mini-sparklines).
   - Verify programmatically before rendering that `bottom_chart_filled == 125/125`.

2. **Hero Screenshot (`screenshot.png`, `136 × 48` cells)**
   - Mode: `Power¹` (`sort:total`, grouped).
   - Expanded Hardware nodes: `system` (Mac model), `SoC`, `CPU`, and **`S-Cores`** (`pcpu`, showing individual Super cores with live `MHz`, `°C`, usage bars, `W`, `mWh`, and `%`).
   - Keep `Power Adapter`, `P-Cores`, `GPU`, `ANE`, `Fabric`, `VRM`, `Display`, `Storage`, `Connectivity & Ports`, and `Cooling` collapsed.
   - Place the cursor on the top-level Mac hardware row (`system`) so the bottom chart displays total system watts and the Kirchhoff subsystem Inspector (`SoC · VRM · Disp · Conn`).

3. **Software Mode Tab Screenshots (`screenshots/tab-{memory,disk,network,wakeups}.png`, 2×2 grid, identical `136 × 30` cells / `1948 × 1086` px)**
   - **All 4 mini screenshots MUST share the exact same cell & pixel dimensions (`136 × 30` / `1948 × 1086` px)** so the 2×2 grid in `README.md` aligns cleanly without height mismatches.
   - Note: There is no separate `tab-power.png` because `Power¹` is already shown in the main hero `screenshot.png`, giving a clean `1 hero + 2×2` README layout.
   - Collapse the Mac hardware subtree (`system`) with `h` so focus is entirely on `Power Supply` + `Software [ Power¹ | Memory² | Disk³ | Net⁴ | Wakeups⁵ ]` + the bottom chart.
   - Keep multi-process apps (such as `Cursor`) collapsed on `tab-memory.png`.
   - **`screenshots/tab-network.png` (`Net⁴`)**:
     - Spawn a standalone child process under `/bin/zsh -c` (so `zsh` acts as a session boundary and the helper appears as an independent top-level process) that fetches pages over persistent HTTPS keep-alive sockets from **`www.google.com` (`google.com`), `github.com`, `www.apple.com` (`apple.com`), and `www.amazon.com` (`amazon.com`)**, passing those URLs in `argv`.
     - Run the helper continuously across the 34-second warmup so both its process chart and `All Processes [Net]` fill all `125/125` columns.
     - Select and **expand** (`l` / `→`) that subprocess so its per-domain rows (`⇄ github.com`, `⇄ apple.com`, `⇄ google.com`, `⇄ amazon.com`) and expandable `↓ Download` / `↑ Upload` breakdown are clearly visible.

4. **PNG Compression & Git LFS**
   - Pass every generated PNG through TinyPNG quantization followed by `zopflipng -m -y <file> <file>`.
   - Stage with `git add` and confirm via `git lfs ls-files` that every `.png` is stored as an LFS object.

## Quick Verification Checklist

- [ ] `cargo build --release` is up to date before capturing.
- [ ] Bottom chart has `125/125` non-empty columns (no empty left gap).
- [ ] Truecolor ITU-T T.416 colon SGR sequences (`\x1b[38:2::R:G:Bm`) are parsed so thermal greens/yellows/oranges/reds and white `macpow` self-highlight render accurately.
- [ ] `screenshot.png` has `S-Cores` expanded; `screenshots/tab-*.png` have Hardware (`system`) collapsed.
- [ ] `screenshots/tab-network.png` shows the expanded subprocess with `google.com`, `github.com`, `apple.com`, and `amazon.com`.
