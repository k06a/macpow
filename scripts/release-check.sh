#!/usr/bin/env bash
set -euo pipefail

# The verification pipeline of macpow, in full. This script is its one
# definition: ARCHITECTURE.md (section 5) and the README describe it, and
# .github/workflows/ci.yml runs the part of it that a hosted runner can.
#
# It needs a real Apple Silicon Mac: steps 5 and 7 read IOReport, the SMC, the
# battery and the display. A hosted CI runner is a virtual machine without
# them, so CI differs in exactly two steps:
#   step 5: only `cargo test --locked --lib --bins --test cf_utils --test cli`
#           (the tests that need no hardware);
#   step 7: only the `ui_and_pipeline` benchmark (`data_sources` reads hardware).
# Step 1 needs network access (it asks crates.io when each locked version was
# published).
#
# Pass `--coverage` to additionally compute LLVM source-based line/function coverage.

cd "$(dirname "$0")/.."

echo "==> [1/8] Checking that every locked dependency is at least 7 days old..."
python3 -I .github/scripts/lock-age.py Cargo.lock 7

echo "==> [2/8] Checking formatting (cargo fmt)..."
cargo fmt --all -- --check

echo "==> [3/8] Checking lints, #![forbid(unsafe_code)] boundaries & SAFETY comments (cargo clippy)..."
cargo clippy --all-targets --locked -- -D warnings

echo "==> [4/8] Checking library-only build (--no-default-features)..."
cargo check --locked --no-default-features --lib

echo "==> [5/8] Running full unit + hardware integration test suite..."
cargo test --locked

echo "==> [6/8] Building optimized release binary & running live CPU/Memory/Net/Disk/FPS profiler..."
cargo build --release --locked
cargo test --release --locked --lib interactive_scroll_tab_switch_and_click_latency_quality_gate -- --nocapture
cargo test --release --locked --test release_profile -- --nocapture

echo "==> [7/8] Running Criterion benchmark suites (UI pipeline + live data sources)..."
cargo bench --locked --bench ui_and_pipeline -- --warm-up-time 1 --measurement-time 1
cargo bench --locked --bench data_sources -- --warm-up-time 1 --measurement-time 1

echo "==> [8/8] Verifying crates.io package manifest..."
cargo package --locked --allow-dirty >/dev/null

if [[ "${1:-}" == "--coverage" ]]; then
  echo "==> [Bonus] Generating LLVM source-based coverage report..."
  LLVM_BIN="$(rustc --print target-libdir)/../bin"
  if [[ ! -x "$LLVM_BIN/llvm-profdata" ]]; then
    rustup component add llvm-tools-preview
  fi
  COV_DIR="$(mktemp -d /tmp/macpow-cov.XXXXXX)"
  trap 'rm -rf "$COV_DIR"' EXIT
  LLVM_PROFILE_FILE="$COV_DIR/macpow-%p-%m.profraw" \
    CARGO_TARGET_DIR="$COV_DIR/target" \
    RUSTFLAGS="-C instrument-coverage" \
    cargo test --locked
  "$LLVM_BIN/llvm-profdata" merge -sparse "$COV_DIR"/*.profraw -o "$COV_DIR/merged.profdata"
  python3 - "$LLVM_BIN/llvm-cov" "$COV_DIR" << 'PY'
import os, subprocess, sys
llvm_cov, cov_dir = sys.argv[1], sys.argv[2]
cands = []
for root, _, files in os.walk(os.path.join(cov_dir, "target", "debug")):
    if "build-script" in root: continue
    for f in files:
        if f.endswith((".d", ".dylib", ".rlib", ".rmeta", ".o")) or "build_script" in f: continue
        p = os.path.join(root, f)
        if os.access(p, os.X_OK) and os.path.isfile(p):
            if "__llvm_covmap" in subprocess.run(["otool", "-l", p], capture_output=True, text=True).stdout:
                cands.append(p)
cmd = [llvm_cov, "report", f"-instr-profile={cov_dir}/merged.profdata", "--ignore-filename-regex=(\\.cargo/registry|/rustc/|tests/)"]
for p in cands:
    cmd.extend(["-object", p])
subprocess.run(cmd, check=True)
PY
fi

echo "✓ All release gates passed."
