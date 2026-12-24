#!/usr/bin/env bash
# Writes the dumps of this Mac to dumps/<model>-<chip>-macOS-<version>/ with
# `macpow --report`:
#
#   ioreport.txt   what `macpow --dump` prints: IOReport channels, DVFS tables, topology
#   smc.txt        what `macpow --dump-smc` prints: SMC keys, serial numbers blanked
#
# and then looks for this Mac's own identifiers in what was written, a second
# time and by other means than macpow itself: with `ioreg` and `grep`, and
# for an attached charger too, which macpow does not look for. It exits with 1,
# naming the places, if one is there: do not publish the directory then.
#
# Usage: dumps/collect.sh [path/to/macpow]
#        (default: target/release/macpow of this checkout, else `macpow` in PATH)
set -euo pipefail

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

# macpow names the directory, blanks the keys that hold a serial number and
# prints the path of the directory, alone, on stdout.
out="$("$macpow" --report "$here")"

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

if [[ "$found" -ne 0 ]]; then
  echo "An identifier of this Mac is in the files of $out." >&2
  echo "Do not publish them. macpow should have blanked the key: please report" >&2
  echo "its name (not its value) at https://github.com/k06a/macpow/issues" >&2
  exit 1
fi
echo "Looked again for $checked identifiers of this Mac in both files: none found."
echo "Ready to commit: $out"
