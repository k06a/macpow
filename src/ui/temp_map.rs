use crate::smc::TEMP_CATEGORY_OTHER;
use crate::types::TempSensor;
use std::collections::BTreeMap;

/// The readings of one category of sensors.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CategoryTemps {
    pub values: Vec<f32>,
    /// At least one of the values is not from this sample: its sensor could
    /// not be read and its last reading stands in (`TempSensor::stale`).
    pub stale: bool,
}

pub fn temps_by_category(temps: &[TempSensor]) -> BTreeMap<String, CategoryTemps> {
    temps
        .iter()
        .filter(|t| t.category != TEMP_CATEGORY_OTHER)
        .fold(BTreeMap::new(), |mut m, t| {
            let entry: &mut CategoryTemps = m.entry(t.category.clone()).or_default();
            entry.values.push(t.value_celsius);
            entry.stale |= t.stale;
            m
        })
}

/// Apple SMC suffixes use a base-62 alphabet: `0-9, A-Z, a-z`.
/// Returns the ordinal position (0..62) or `None` for non-base-62 chars.
pub fn suffix_to_base62(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        'A'..='Z' => Some(c as u32 - 'A' as u32 + 10),
        'a'..='z' => Some(c as u32 - 'a' as u32 + 36),
        _ => None,
    }
}

/// Given a sorted list of `(suffix_char, temperature)` pairs from one SMC bank,
/// group them into per-core sensor clusters and return the max temp per core.
pub fn group_sensor_suffixes(
    sorted_pairs: &[(char, f32)],
    stale_suffixes: &[char],
) -> Vec<(f32, bool)> {
    if sorted_pairs.is_empty() {
        return Vec::new();
    }

    let mut mega_groups: Vec<Vec<(f32, char)>> = Vec::new();
    let mut current: Vec<(f32, char)> = vec![(sorted_pairs[0].1, sorted_pairs[0].0)];
    let mut prev_pos = suffix_to_base62(sorted_pairs[0].0).unwrap_or(0);

    for &(ch, val) in &sorted_pairs[1..] {
        let pos = suffix_to_base62(ch).unwrap_or(prev_pos + 10);
        if pos.wrapping_sub(prev_pos) > 1 {
            mega_groups.push(std::mem::take(&mut current));
        }
        current.push((val, ch));
        prev_pos = pos;
    }
    if !current.is_empty() {
        mega_groups.push(current);
    }

    let mut core_temps = Vec::new();
    for mg in &mega_groups {
        for chunk in mg.chunks(3) {
            let max_t = chunk
                .iter()
                .map(|(v, _)| *v)
                .fold(f32::NEG_INFINITY, f32::max);
            let any_stale = chunk.iter().any(|(_, ch)| stale_suffixes.contains(ch));
            core_temps.push((max_t, any_stale));
        }
    }
    core_temps
}

const BASE62_CHARS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn bank_die(bank: char) -> usize {
    match bank {
        '0'..='4' => 0,
        '5'..='9' => 1,
        'A'..='E' => 2,
        'F'..='J' => 3,
        _ => 0, // includes single-die `Tex*` (`bank == 'x'`)
    }
}

fn die_bank_char(die: usize, offset: usize) -> char {
    let idx = die * 5 + offset;
    BASE62_CHARS.get(idx).copied().unwrap_or(b'0') as char
}

fn bank_is_placeholder(pairs: &[(char, f32)]) -> bool {
    if pairs.len() < 7 {
        return false;
    }
    let min = pairs.iter().map(|(_, v)| *v).fold(f32::INFINITY, f32::min);
    let max = pairs
        .iter()
        .map(|(_, v)| *v)
        .fold(f32::NEG_INFINITY, f32::max);
    max - min < 0.25
}

pub type CoreTemps = Vec<(f32, bool)>;

/// CPU probes of an M6 (6 E + 2 S + 4 P cores), by core type. Which probe sits
/// on which core of a type is not known (exelban/stats#3668), so the generic
/// mapping below would hand Super-core readings to Performance cores.
const M6_SUPER: [&str; 4] = ["Tp07", "Tp09", "Tp0g", "Tp0j"];
const M6_PERFORMANCE: [&str; 8] = [
    "Tp05", "Tp0E", "Tp0G", "Tp0I", "Tp0L", "Tp0b", "Tp0d", "Tp0m",
];
const M6_EFFICIENCY: [&str; 3] = ["Te07", "Te08", "Te09"];

/// Every M6 core with the hottest probe of its type, in the order its cores
/// are listed (E; then S before P). `None` on any other sensor layout.
fn m6_core_temps(
    temps: &[TempSensor],
    e_count: usize,
    p_count: usize,
) -> Option<(CoreTemps, CoreTemps)> {
    if (e_count, p_count) != (6, 6) {
        return None;
    }
    let hottest = |keys: &[&str]| -> Option<(f32, bool)> {
        keys.iter()
            .try_fold((f32::NEG_INFINITY, false), |(max, stale), key| {
                let t = temps.iter().find(|t| t.key == *key)?;
                Some((max.max(t.value_celsius), stale | t.stale))
            })
    };
    let efficiency = hottest(&M6_EFFICIENCY)?;
    let performance = hottest(&M6_PERFORMANCE)?;
    let mut fast = vec![hottest(&M6_SUPER)?; 2];
    fast.extend([performance; 4]);
    Some((vec![efficiency; e_count], fast))
}

/// Universal mapping of SMC temperature keys to per-core CPU temperatures.
pub fn selected_cpu_core_temps(
    temps: &[TempSensor],
    e_count: usize,
    p_count: usize,
) -> (CoreTemps, CoreTemps) {
    if e_count == 0 && p_count == 0 {
        return (Vec::new(), Vec::new());
    }
    if let Some(m6) = m6_core_temps(temps, e_count, p_count) {
        return m6;
    }

    let mut te_banks: BTreeMap<char, Vec<(char, f32)>> = BTreeMap::new();
    let mut tp_banks: BTreeMap<char, Vec<(char, f32)>> = BTreeMap::new();
    let mut te_stale: BTreeMap<char, Vec<char>> = BTreeMap::new();
    let mut tp_stale: BTreeMap<char, Vec<char>> = BTreeMap::new();

    for t in temps.iter().filter(|t| t.category == "CPU") {
        let bytes = t.key.as_bytes();
        if bytes.len() != 4 || bytes[0] != b'T' {
            continue;
        }
        let sensor_type = bytes[1] as char;
        let bank = bytes[2] as char;
        let suffix = bytes[3] as char;
        if suffix_to_base62(suffix).is_none() {
            continue;
        }
        let entry = (suffix, t.value_celsius);
        match sensor_type {
            'e' => {
                te_banks.entry(bank).or_default().push(entry);
                if t.stale {
                    te_stale.entry(bank).or_default().push(suffix);
                }
            }
            'p' => {
                tp_banks.entry(bank).or_default().push(entry);
                if t.stale {
                    tp_stale.entry(bank).or_default().push(suffix);
                }
            }
            _ => {}
        }
    }

    let sort_bank = |bank: &mut Vec<(char, f32)>| {
        bank.sort_by_key(|&(ch, _)| suffix_to_base62(ch).unwrap_or(0));
    };
    for bank in te_banks.values_mut() {
        sort_bank(bank);
    }
    for bank in tp_banks.values_mut() {
        sort_bank(bank);
    }

    let n_dies = {
        let max_die = te_banks
            .keys()
            .chain(tp_banks.keys())
            .map(|&c| bank_die(c))
            .max()
            .unwrap_or(0);
        match max_die {
            0 => 1,
            1 => 2,
            _ => 4,
        }
    };
    let e_per_die = e_count / n_dies.max(1);
    let p_per_die = p_count / n_dies.max(1);

    let mut all_e_temps: Vec<(f32, bool)> = Vec::new();
    let mut all_p_temps: Vec<(f32, bool)> = Vec::new();
    let empty_stale: Vec<char> = Vec::new();

    for die in 0..n_dies {
        let te_die_pairs: Vec<(char, f32)> = te_banks
            .iter()
            .filter(|(&b, pairs)| bank_die(b) == die && !bank_is_placeholder(pairs))
            .flat_map(|(_, pairs)| pairs.iter().copied())
            .collect();
        let te_die_stale: Vec<char> = te_stale
            .iter()
            .filter(|(&b, _)| bank_die(b) == die)
            .flat_map(|(_, s)| s.iter().copied())
            .collect();

        let te_die: Vec<(f32, bool)> = if te_die_pairs.len() == e_per_die {
            let mut sorted = te_die_pairs;
            sorted.sort_by_key(|&(ch, _)| suffix_to_base62(ch).unwrap_or(0));
            sorted
                .into_iter()
                .map(|(ch, v)| (v, te_die_stale.contains(&ch)))
                .collect()
        } else {
            te_banks
                .iter()
                .filter(|(&b, pairs)| bank_die(b) == die && !bank_is_placeholder(pairs))
                .flat_map(|(&b, pairs)| {
                    let stale = te_stale
                        .get(&b)
                        .map(|s| s.as_slice())
                        .unwrap_or(&empty_stale);
                    group_sensor_suffixes(pairs, stale)
                })
                .collect()
        };

        let e_ok = !te_die.is_empty();
        all_e_temps.extend(te_die.iter().take(e_per_die));

        let p_bank_1 = die_bank_char(die, 1);
        let p_bank_2 = die_bank_char(die, 2);
        let primary_bank = die_bank_char(die, 0);

        let mut p_groups: Vec<(f32, bool)> = Vec::new();
        for &target_bank in &[p_bank_1, p_bank_2] {
            if let Some(pairs) = tp_banks.get(&target_bank) {
                if !bank_is_placeholder(pairs) {
                    let stale = tp_stale
                        .get(&target_bank)
                        .map(|s| s.as_slice())
                        .unwrap_or(&empty_stale);
                    p_groups.extend(group_sensor_suffixes(pairs, stale));
                }
            }
        }

        let skip = if p_per_die > 0 && p_groups.len() > p_per_die {
            e_per_die
        } else {
            0
        };
        let p_slice: Vec<(f32, bool)> = p_groups
            .iter()
            .skip(skip)
            .take(p_per_die)
            .copied()
            .collect();

        let split_adequate = e_ok && p_slice.len() >= p_per_die;

        let primary_stale = tp_stale
            .get(&primary_bank)
            .map(|s| s.as_slice())
            .unwrap_or(&empty_stale);
        let primary_groups: Vec<(f32, bool)> = tp_banks
            .get(&primary_bank)
            .filter(|pairs| !bank_is_placeholder(pairs))
            .map(|pairs| group_sensor_suffixes(pairs, primary_stale))
            .unwrap_or_default();
        let primary_has_all = primary_groups.len() >= e_per_die + p_per_die;

        if split_adequate {
            if !e_ok && e_per_die > 0 && skip > 0 {
                all_e_temps.extend(p_groups.iter().take(e_per_die));
            }
            all_p_temps.extend(p_slice);
        } else if primary_has_all {
            if !e_ok {
                all_e_temps.extend(primary_groups.iter().take(e_per_die));
            }
            all_p_temps.extend(primary_groups.iter().skip(e_per_die).take(p_per_die));
        } else if !p_slice.is_empty() {
            if !e_ok && e_per_die > 0 && skip > 0 {
                all_e_temps.extend(p_groups.iter().take(e_per_die));
            }
            all_p_temps.extend(p_slice);
        } else if (tp_banks.contains_key(&p_bank_1) || tp_banks.contains_key(&p_bank_2))
            && !primary_groups.is_empty()
        {
            let skip = if e_ok { e_per_die } else { 0 };
            all_p_temps.extend(primary_groups.iter().skip(skip).take(p_per_die));
        }
    }

    if !all_e_temps.is_empty() || !all_p_temps.is_empty() {
        return (all_e_temps, all_p_temps);
    }

    let tp0_stale: Vec<char> = tp_stale.get(&'0').cloned().unwrap_or_default();
    let mut fallback_vals: Vec<(u32, f32, bool)> = temps
        .iter()
        .filter(|t| t.category == "CPU" && t.key.starts_with("Tp0"))
        .filter_map(|t| {
            let suffix = t.key.as_bytes().get(3).copied()? as char;
            Some((
                suffix_to_base62(suffix)?,
                t.value_celsius,
                tp0_stale.contains(&suffix),
            ))
        })
        .collect();
    fallback_vals.sort_by_key(|&(pos, _, _)| pos);
    let flat: Vec<(f32, bool)> = fallback_vals.into_iter().map(|(_, v, s)| (v, s)).collect();
    let flat_vals: Vec<f32> = flat.iter().map(|(v, _)| *v).collect();

    if flat.len() >= e_count + p_count && !is_placeholder_temp_bank(&flat_vals, e_count + p_count) {
        let e = if all_e_temps.len() == e_count {
            all_e_temps
        } else {
            flat.iter().take(e_count).copied().collect()
        };
        let p = if all_p_temps.len() == p_count {
            all_p_temps
        } else {
            flat.iter().skip(e_count).take(p_count).copied().collect()
        };
        return (e, p);
    }

    (all_e_temps, all_p_temps)
}

fn is_placeholder_temp_bank(vals: &[f32], expected_count: usize) -> bool {
    if vals.len() <= expected_count.saturating_mul(2) {
        return false;
    }
    let min = vals.iter().copied().fold(f32::INFINITY, f32::min);
    let max = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    max - min < 0.25
}
