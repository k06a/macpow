# Dumps

Raw diagnostics of the machines macpow was checked on, one directory per machine:
`<model identifier>-<chip>-macOS-<version>/`.

| File | Command | Contents |
|---|---|---|
| `ioreport.txt` | `macpow --dump` | IOReport channels with their raw values, DVFS tables, CPU topology |
| `smc.txt` | `macpow --dump-smc` | every SMC key: type, decoded value, raw bytes |

## Adding a machine

```bash
cargo build --release
./dumps/collect.sh
```

The script runs `macpow --report dumps`, which names the directory, writes both files and blanks what has to be blanked, and then checks the result once more. Commit the directory it reports.

Use a build of this checkout, not an older installed `macpow`: versions before 0.3.0 have no `--report`, print the state channels of `ioreport.txt` as `-9223372036854775808`, and print the battery's serial number in `smc.txt`.

## What is blanked

`ioreport.txt` needs nothing: it holds channel names, counters and frequency tables.

In `smc.txt` the bytes of some keys are replaced with `xx` (the key, its type and its length stay):

| Key | Holds |
|---|---|
| `BMSN` | battery serial number |
| `bey0` | battery serial number (second copy) |
| any other | a key in whose bytes macpow finds this Mac's serial number, hardware UUID or battery serial number |

The first two are blanked by name (`SERIAL_KEYS` in `src/diagnostics.rs`). The third rule is for a model that keeps a serial number under another key.

Everything else is written as the SMC returned it. That includes dozens of payloads nobody has decoded (`MSXK`, `KDD0`, `D1UI`–`D4UI`, `zSEm`, …); whether any of them is unique to a machine is not known. `D1is`–`D4is` look by their names like the charger's serial number; they were empty on the one machine checked.

## The check

`macpow --report` searches both texts for the identifiers it blanks, before it writes them, and writes nothing if one is found.

`collect.sh` then looks again, with `ioreg` and `grep` instead of macpow's own code, for the serial number, the hardware UUID, the battery's (and an attached charger's) serial number, and the MAC addresses of the built-in ports, which macpow does not look for. Each is searched as text and as raw bytes in either byte order. If one is found the script exits with 1 and names the keys: do not publish the directory, and report the key's name (not its value) in an issue.

Neither check can find an identifier it does not know. If you check by hand: `smc.txt` prints text keys only as hex, so searching for a serial number as text finds nothing even when it is there.
