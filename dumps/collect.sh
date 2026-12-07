#!/usr/bin/env bash
# Writes the dumps of this Mac to dumps/<model>-<chip>-macOS-<version>/:
#
#   ioreport.txt   macpow --dump       IOReport channels, DVFS tables, topology
#   smc.txt        macpow --dump-smc   SMC keys, with the keys below blanked
#
# and then looks for this Mac's own identifiers in what it wrote. It exits
# with 1, naming the places, if one is still there: do not publish the
# directory then.
#
# Usage: dumps/collect.sh [path/to/macpow]
#        (default: target/release/macpow of this checkout, else `macpow` in PATH)
set -euo pipefail

# SMC keys whose bytes are replaced with `xx` (the key, its type and the
# number of bytes stay). Both hold the battery's serial number as text.
# The same keys are named in the README ("Reporting New Hardware").
#
# Everything else is written as the SMC returned it, including payloads
# nobody has decoded. The check below is what stands between those and a
# serial number in a key not listed here; it knows only the identifiers
# that it reads from this Mac (see `check_text` and `check_bytes` calls).
BLANKED_KEYS="BMSN bey0"

here="$(cd "$(dirname "$0")" && pwd)"
macpow="${1:-}"
if [[ -z "$macpow" ]]; then
  if [[ -x "$here/../target/release/macpow" ]]; then
    macpow="$here/../target/release/macpow"
  else
    macpow="$(command -v macpow || true)"
  fi
fi
if [[ -z "$macpow" || ! -x "$macpow" ]]; then
  echo "macpow not found: build it (cargo build --release) or pass its path" >&2
  exit 2
fi

model="$(sysctl -n hw.model)"
chip="$(sysctl -n machdep.cpu.brand_string | sed -e 's/^Apple //' -e 's/ /-/g')"
os="$(sw_vers -productVersion)"
out="$here/$model-$chip-macOS-$os"
mkdir -p "$out"

"$macpow" --dump > "$out/ioreport.txt"
# Only the bytes are touched: what follows "(bytes " on the line of a listed key.
"$macpow" --dump-smc | awk -v keys="$BLANKED_KEYS" '
  BEGIN { n = split(keys, k, " "); for (i = 1; i <= n; i++) blank[k[i]] = 1 }
  ($1 in blank) && (at = index($0, "(bytes ")) {
    bytes = substr($0, at + 7)
    gsub(/[0-9a-f][0-9a-f]/, "xx", bytes)
    $0 = substr($0, 1, at + 6) bytes
  }
  { print }
' > "$out/smc.txt"

# ── Is anything that identifies this Mac still in there? ─────────────────────

found=0
checked=0

# "ab cd ef" for the bytes of the text $1, as smc.txt prints them.
hex_of_text() { printf '%s' "$1" | xxd -p | tr -d '\n' | sed -e 's/../& /g' -e 's/ $//'; }
# "ef cd ab" for "ab cd ef".
reversed() { echo "$1" | awk '{ for (i = NF; i > 0; i--) printf "%s%s", $i, (i > 1 ? " " : "\n") }'; }

# Reports where the fixed string $2 occurs in file $3; $1 says what it is.
# The value itself is not printed.
report() {
  local what="$1" pattern="$2" file="$3" lines
  lines="$(grep -n -i -F -e "$pattern" "$file" | awk -F: '{ split($2, f, " "); printf "%s (line %s) ", f[1], $1 }' || true)"
  if [[ -n "$lines" ]]; then
    echo "  FOUND $what in $(basename "$file"): $lines" >&2
    found=1
  fi
}

# Raw bytes "ab cd ef", in either byte order, in the bytes of smc.txt.
check_bytes() {
  local what="$1" hex="$2"
  [[ -n "$hex" ]] || return 0
  report "$what (bytes)" "$hex" "$out/smc.txt"
  report "$what (bytes, reversed)" "$(reversed "$hex")" "$out/smc.txt"
}

# A text identifier: as text in both files, and as its bytes in smc.txt.
# Values shorter than 4 characters are skipped: they match by accident.
check_text() {
  local what="$1" value="$2"
  [[ ${#value} -ge 4 ]] || return 0
  checked=$((checked + 1))
  report "$what" "$value" "$out/ioreport.txt"
  report "$what" "$value" "$out/smc.txt"
  check_bytes "$what" "$(hex_of_text "$value")"
}

# One value per line of every property called $2 of the IOKit class $1.
registry_values() {
  ioreg -r -c "$1" -w0 -l 2>/dev/null |
    grep -o -E "\"($2)\" ?= ?\"?[^\",})]+" | sed -E 's/^"[^"]*" ?= ?"?//' | sort -u || true
}

while IFS= read -r value; do check_text "the serial number" "$value"; done \
  < <(registry_values IOPlatformExpertDevice 'IOPlatformSerialNumber')
while IFS= read -r value; do
  check_text "the hardware UUID" "$value"
  check_bytes "the hardware UUID" "$(echo "$value" | tr -d '-' | tr 'A-F' 'a-f' | sed -e 's/../& /g' -e 's/ $//')"
done < <(registry_values IOPlatformExpertDevice 'IOPlatformUUID')
# The battery's serial number, and the charger's where one is plugged in.
while IFS= read -r value; do check_text "a battery or charger serial number" "$value"; done \
  < <(registry_values AppleSmartBattery 'Serial|SerialString|SerialNumber|BatterySerialNumber')
# MAC addresses of the built-in ports. Addresses that are mostly zeros are
# skipped: small counters look the same.
while IFS= read -r mac; do
  hex="$(echo "$mac" | tr ':' ' ')"
  nonzero="$(echo "$hex" | tr ' ' '\n' | grep -c -v '^00$' || true)"
  if [[ "$nonzero" -ge 4 ]]; then
    checked=$((checked + 1))
    check_bytes "a MAC address" "$hex"
  fi
done < <(networksetup -listallhardwareports 2>/dev/null | awk '/Ethernet Address/ { print $3 }' | grep -E '^([0-9a-f]{2}:){5}[0-9a-f]{2}$' | sort -u || true)

blanked="$(grep -E '\(bytes xx' "$out/smc.txt" | awk '{ printf "%s ", $1 }' || true)"
echo "Wrote $out/ioreport.txt ($(wc -l < "$out/ioreport.txt" | tr -d ' ') lines)"
echo "Wrote $out/smc.txt ($(wc -l < "$out/smc.txt" | tr -d ' ') keys; blanked: ${blanked:-none of the listed keys exist here})"
if [[ "$found" -ne 0 ]]; then
  echo "An identifier of this Mac is in the files above. Do not publish them:" >&2
  echo "add the key to BLANKED_KEYS in $0 and run it again." >&2
  exit 1
fi
echo "Looked for $checked identifiers of this Mac in both files: none found."
echo "The other payloads of smc.txt are published as they are, decoded or not."
