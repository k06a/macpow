# Dumps

Raw diagnostics of the machines macpow was checked on, one directory per machine:
`<model identifier>-<chip>-macOS-<version>/`.

| File | Command | Contents |
|---|---|---|
| `ioreport.txt` | `macpow --dump` | IOReport channels with their raw values, DVFS tables, CPU topology |
| `smc.txt` | `macpow --dump-smc` | every SMC key: type, decoded value, raw bytes |

## Adding a machine

With an installed macpow:

```bash
macpow --report
```

It names the directory after the machine, writes both files into it, blanks what has to be blanked and says what it did. Attach the two files to an issue, or add the directory here in a pull request.

From a checkout, `./dumps/collect.sh` (after `cargo build --release`) does the same into `dumps/` and then checks the result once more by other means.

Use a build that has the rules below. Older ones print the serial number of an attached charger, and versions before 0.3.0 the battery's too.

## What is blanked

`ioreport.txt` needs nothing: it holds channel names, counters and frequency tables.

In `smc.txt` the bytes of some keys are replaced with `xx` (the key, its type and its length stay):

| Key | Holds |
|---|---|
| `BMSN`, `bey0` | battery serial number |
| `D1is`–`D4is` | serial number of the charger on that port |
| `RECI` | by its form the chip's unique ID (ECID) |
| `D1UI`–`D4UI` | by their form the UUIDs of the USB-C ports |
| `sPST` | four bytes that differ on every machine, meaning unknown |
| any other | a key in whose bytes macpow finds this Mac's serial number, hardware UUID, battery serial number or a MAC address |
| any other | a key with 6 bytes or more that nobody has looked at yet |

The first five rows are `SERIAL_KEYS` in `src/diagnostics.rs`. The last one is for the next chip: a new key is blanked until it is added to `REVIEWED_KEYS` there. Measurements (`flt `, `ioft`, `sp78`), payloads of only zeros or only `ff`, and payloads shorter than 6 bytes are always written. Keys that were looked at and stay blanked, because nobody can say what they hold: `KDD0`, `KDD1`, `BMDA`, `sEEC`; and `BMDT`, the battery's date of manufacture.

To add a key to `REVIEWED_KEYS`, look at its bytes with `macpow --dump-smc --unredacted` on your own Mac.

## The check

`macpow --report` searches both texts for the identifiers above before it writes them, and writes nothing if one is found. A test goes through the dumps in this directory and fails if one holds a key that the rules blank.

`collect.sh` looks again, with `ioreg` and `grep` instead of macpow's own code, for the same identifiers and an attached charger's serial number. Each is searched as text and as raw bytes in either byte order. If one is found the script exits with 1 and names the keys: do not publish the directory, and report the key's name (not its value) in an issue.

If you check by hand: `smc.txt` prints text keys only as hex, so searching for a serial number as text finds nothing even when it is there.

## Mac18,1-M6-macOS-27

Put together by hand from the output of `macpow --dump` and `--dump-smc` that the machine's owner sent, not written by `collect.sh`. So:

- The exact macOS version is not known, only that it is 27.
- The search for this Mac's own identifiers was not run on that machine. The keys were looked through by hand instead.
