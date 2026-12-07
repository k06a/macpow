//! Integration tests: validate that each data source returns sensible values
//! on real Apple Silicon hardware. Run with `cargo test`.

use macpow::battery;
use macpow::ioreport::IOReportSampler;
use macpow::metrics;
use macpow::smc::SmcConnection;
use macpow::types::*;

// ── Wattage sanity ranges for Apple Silicon laptops ──────────────────────────

const MAX_CPU_W: f32 = 60.0; // M3/M5 Ultra worst-case
const MAX_GPU_W: f32 = 80.0;
const MAX_ANE_W: f32 = 10.0;
const MAX_DRAM_W: f32 = 20.0;
const MAX_SOC_W: f32 = 120.0;
const MAX_SYS_W: f32 = 200.0; // MacBook Pro + charger overhead
const MAX_DISPLAY_W: f32 = 15.0; // XDR at full HDR
const MAX_KEYBOARD_W: f32 = 0.6;
const MAX_AUDIO_W: f32 = 2.0;
const MAX_FAN_W: f32 = 2.0;
const MAX_BATTERY_W: f64 = 150.0; // abs(drain), charging or discharging

// ── IOReport SoC Power ──────────────────────────────────────────────────────

#[test]
fn ioreport_sampler_creates() {
    let sampler = IOReportSampler::new();
    assert!(
        sampler.is_ok(),
        "IOReportSampler should initialize on Apple Silicon"
    );
}

#[test]
fn ioreport_sample_and_delta() {
    let sampler = IOReportSampler::new().unwrap();
    let s1 = sampler.sample().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let s2 = sampler.sample().unwrap();
    let soc = sampler.parse_power(&s1, &s2).unwrap();

    assert!(soc.cpu_w >= 0.0, "CPU power must be non-negative");
    assert!(
        soc.cpu_w < MAX_CPU_W,
        "CPU power {} W exceeds max {}",
        soc.cpu_w,
        MAX_CPU_W
    );
    assert!(soc.gpu_w >= 0.0 && soc.gpu_w < MAX_GPU_W);
    assert!(soc.ane_w >= 0.0 && soc.ane_w < MAX_ANE_W);
    assert!(soc.dram_w >= 0.0 && soc.dram_w < MAX_DRAM_W);
    assert!(soc.total_w >= 0.0 && soc.total_w < MAX_SOC_W);

    let sum = soc.cpu_w
        + soc.gpu_w
        + soc.ane_w
        + soc.dram_w
        + soc.gpu_sram_w
        + soc.isp_w
        + soc.display_soc_w
        + soc.display_ext_w
        + soc.pcie_w
        + soc.media_w
        + soc.fabric_w;
    let diff = (soc.total_w - sum).abs();
    assert!(
        diff < 0.001,
        "total_w should equal sum of components, diff={}",
        diff
    );
}

#[test]
fn ioreport_cpu_clusters_populated() {
    let sampler = IOReportSampler::new().unwrap();
    let s1 = sampler.sample().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let s2 = sampler.sample().unwrap();
    let soc = sampler.parse_power(&s1, &s2).unwrap();

    assert!(
        !soc.ecpu_clusters.is_empty(),
        "E-core clusters should be detected"
    );
    assert!(
        !soc.pcpu_cluster.cores.is_empty(),
        "P-core cores should be detected"
    );

    let detected_cores: usize = soc
        .ecpu_clusters
        .iter()
        .map(|cluster| cluster.cores.len())
        .sum::<usize>()
        + soc.pcpu_cluster.cores.len();
    let host_cores = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(detected_cores);
    assert!(
        detected_cores > 0 && detected_cores <= host_cores,
        "detected CPU core count should be within host parallelism bounds (detected={}, host={})",
        detected_cores,
        host_cores
    );

    soc.ecpu_clusters.iter().for_each(|cluster| {
        assert!(
            !cluster.cores.is_empty(),
            "E-cluster {} should have cores",
            cluster.name
        );
        cluster.cores.iter().for_each(|core| {
            assert!(
                core.watts >= 0.0 && core.watts < 10.0,
                "E-core {} watts {} out of range",
                core.name,
                core.watts
            );
        });
    });
    soc.pcpu_cluster.cores.iter().for_each(|core| {
        assert!(
            core.watts >= 0.0 && core.watts < 20.0,
            "P-core {} watts {} out of range",
            core.name,
            core.watts
        );
    });
}

/// On systems where the OS gates the Energy Model (macOS 27+), the figures
/// come from other sources and must still be self-consistent.
#[test]
fn ioreport_gated_sources_are_consistent() {
    let sampler = IOReportSampler::new().unwrap();
    let mut estimator = sampler.estimator();
    let mut prev = sampler.sample().unwrap();
    estimator.seed_core_shares(sampler.core_share_prior(&prev));
    let mut soc = SocPower::default();
    // Long enough for the estimator to notice frozen counters by itself.
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let cur = sampler.sample().unwrap();
        soc = estimator.assemble(sampler.parse_raw(&prev, &cur).unwrap());
        prev = cur;
    }
    if !soc.energy_model_gated {
        // Live Energy Model: nothing is estimated.
        assert!(!soc.cores_estimated && !soc.clusters_estimated && !soc.cpu_estimated);
        return;
    }
    assert!(
        soc.cores_estimated,
        "gated systems have no exact per-core source"
    );
    assert!(
        soc.cpu_w >= 0.0 && soc.cpu_w < MAX_CPU_W,
        "cpu_w {}",
        soc.cpu_w
    );
    if soc.cpu_unavailable {
        assert_eq!(soc.cpu_w, 0.0);
        return;
    }
    let clusters = soc.ecpu_total_w() + soc.pcpu_total_w();
    assert!(
        (clusters - soc.cpu_w).abs() <= 0.05 * soc.cpu_w + 0.05,
        "clusters ({clusters} W) should add up to the CPU total ({} W)",
        soc.cpu_w
    );
    let cores: f32 = soc
        .ecpu_clusters
        .iter()
        .flat_map(|c| c.cores.iter())
        .chain(soc.pcpu_cluster.cores.iter())
        .map(|c| c.watts)
        .sum();
    assert!(
        cores <= clusters + 0.01,
        "cores ({cores} W) are a share of their clusters ({clusters} W)"
    );
    assert!(soc.total_w >= soc.cpu_w + soc.gpu_w - 0.001);
    assert!(soc.total_w < MAX_SOC_W);
}

// ── SMC ──────────────────────────────────────────────────────────────────────

#[test]
fn smc_opens() {
    let smc = SmcConnection::open();
    assert!(smc.is_ok(), "SMC should open on Apple Silicon");
}

#[test]
fn smc_system_power_in_range() {
    let mut smc = SmcConnection::open().unwrap();
    let pstr = smc.read_system_power();
    assert!(pstr >= 0.0, "PSTR should be non-negative");
    assert!(
        pstr < MAX_SYS_W,
        "PSTR {} W exceeds max {}",
        pstr,
        MAX_SYS_W
    );
}

#[test]
fn smc_fans_in_range() {
    let mut smc = SmcConnection::open().unwrap();
    let fans = smc.read_fans();
    fans.iter().for_each(|fan| {
        assert!(fan.actual_rpm >= 0.0, "Fan RPM should be non-negative");
        assert!(
            fan.actual_rpm <= 10000.0,
            "Fan {} RPM {} unreasonable",
            fan.name,
            fan.actual_rpm
        );
        assert!(fan.max_rpm > 0.0, "Fan {} max_rpm should be > 0", fan.name);
        assert!(
            fan.estimated_power_w >= 0.0 && fan.estimated_power_w <= MAX_FAN_W,
            "Fan {} power {} out of range",
            fan.name,
            fan.estimated_power_w
        );
    });
}

#[test]
fn smc_temperatures_in_range() {
    let mut smc = SmcConnection::open().unwrap();
    let handle = smc.start_temp_discovery();
    smc.finish_temp_discovery(handle);
    let temps = smc.read_temperatures();
    assert!(!temps.is_empty(), "Should detect temperature sensors");
    temps.iter().for_each(|t| {
        assert!(
            t.value_celsius > -10.0 && t.value_celsius < 130.0,
            "Sensor {} temp {} °C out of range",
            t.key,
            t.value_celsius
        );
    });
}

// ── Battery ──────────────────────────────────────────────────────────────────

#[test]
fn battery_info_valid() {
    let b = battery::read_battery();
    if !b.present {
        return; // desktop Mac, no battery
    }
    assert!(b.voltage_mv > 0.0, "Voltage should be positive");
    assert!(
        b.voltage_mv < 20000.0,
        "Voltage {} mV unreasonable",
        b.voltage_mv
    );
    assert!(
        b.percent >= 0.0 && b.percent <= 100.0,
        "Battery percent {} out of range",
        b.percent
    );
    assert!(
        b.drain_w.abs() < MAX_BATTERY_W,
        "Battery drain {} W exceeds max {}",
        b.drain_w,
        MAX_BATTERY_W
    );
    assert!(b.max_capacity > 0, "max_capacity should be > 0");
}

// ── Full sampler tick ────────────────────────────────────────────────────────

/// The first snapshot of the sampler that satisfies `ready`.
///
/// A sampler starts with a snapshot of zeros and fills it in as its sources
/// publish. A range check on that first snapshot passes without any source
/// having been read (0 is inside every range), so each test below waits for
/// the source it is about. Fails if that takes more than 10 s.
fn snapshot_when(
    sampler: &metrics::Sampler,
    what: &str,
    ready: impl Fn(&Metrics) -> bool,
) -> Metrics {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let m = sampler.snapshot();
        if ready(&m) {
            return m;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the sampler did not publish {what} within 10 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn sampler_starts_without_waiting_for_its_sources() {
    let started = std::time::Instant::now();
    let sampler = metrics::Sampler::new(500);
    let m = sampler.snapshot();
    // What `Sampler::new` reads itself is there at once ...
    assert!(m.dram_gb > 0, "installed memory is read at start-up");
    // ... and nothing of what the source threads publish is waited for:
    // their first reads take longer than this whole call may.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "Sampler::new and the first snapshot took {:?}",
        started.elapsed()
    );
}

#[test]
fn sampler_publishes_soc_and_system_power() {
    let sampler = metrics::Sampler::new(250);
    let m = snapshot_when(&sampler, "SoC power and the SMC", |m| {
        m.smc.sampled && !m.soc.ecpu_clusters.is_empty() && m.soc.total_w > 0.0
    });
    assert!(
        m.soc.total_w < MAX_SOC_W,
        "SoC power {} W out of range",
        m.soc.total_w
    );
    assert!(
        !m.smc.unavailable,
        "the SMC opens on Apple Silicon hardware"
    );
    assert!(m.smc.system, "every Apple Silicon Mac seen so far has PSTR");
    assert!(
        m.sys_power_w > 0.0 && m.sys_power_w < MAX_SYS_W,
        "system power {} W out of range",
        m.sys_power_w
    );
}

#[test]
fn sampler_display_brightness_in_range() {
    let sampler = metrics::Sampler::new(250);
    let m = snapshot_when(&sampler, "the display", |m| m.published.display);
    if metrics::read_display_brightness().is_none() {
        // No built-in panel (a desktop Mac, a closed lid): nothing is read.
        assert!(!m.display.available);
        assert_eq!(m.display.estimated_power_w, 0.0);
        eprintln!("no readable display brightness here: only the absence was checked");
        return;
    }
    let m = snapshot_when(&sampler, "the display brightness", |m| m.display.available);
    assert!(
        m.display.brightness_pct >= 0.0 && m.display.brightness_pct <= 100.0,
        "Display brightness {} out of range",
        m.display.brightness_pct
    );
    assert!(
        m.display.estimated_power_w >= 0.0 && m.display.estimated_power_w <= MAX_DISPLAY_W,
        "Display power {} out of range",
        m.display.estimated_power_w
    );
    assert!(m.display.max_nits > 0.0, "a panel has a maximum brightness");
    assert!(m.display.width_px > 0 && m.display.height_px > 0);
}

#[test]
fn sampler_keyboard_brightness_in_range() {
    let sampler = metrics::Sampler::new(250);
    let m = snapshot_when(&sampler, "the keyboard backlight", |m| m.published.keyboard);
    assert!(
        m.keyboard.brightness_pct >= 0.0 && m.keyboard.brightness_pct <= 100.0,
        "Keyboard brightness {} out of range",
        m.keyboard.brightness_pct
    );
    // The power is the model of that brightness, not a number of its own.
    let expected = m.keyboard.brightness_pct / 100.0 * metrics::MAX_KEYBOARD_W;
    assert!(
        (m.keyboard.estimated_power_w - expected).abs() < 1e-4
            && m.keyboard.estimated_power_w <= MAX_KEYBOARD_W,
        "Keyboard power {} W at {} % brightness",
        m.keyboard.estimated_power_w,
        m.keyboard.brightness_pct
    );
}

#[test]
fn sampler_audio_power_in_range() {
    let sampler = metrics::Sampler::new(250);
    let m = snapshot_when(&sampler, "audio", |m| m.published.audio);
    assert!(
        m.audio.estimated_power_w >= 0.0 && m.audio.estimated_power_w <= MAX_AUDIO_W,
        "Audio power {} out of range",
        m.audio.estimated_power_w
    );
    if let Some(vol) = m.audio.volume_pct {
        assert!(
            (0.0..=100.0).contains(&vol),
            "Audio volume {} out of range",
            vol
        );
    }
}

#[test]
fn sampler_fan_power_in_range() {
    let sampler = metrics::Sampler::new(250);
    let m = snapshot_when(&sampler, "the SMC", |m| m.smc.sampled);
    // The sampler lists the fans the SMC has, no more and no fewer.
    let direct = SmcConnection::open().unwrap().read_fans();
    assert_eq!(
        m.fans.iter().map(|f| f.id).collect::<Vec<_>>(),
        direct.iter().map(|f| f.id).collect::<Vec<_>>()
    );
    m.fans.iter().for_each(|fan| {
        assert!(
            fan.estimated_power_w >= 0.0 && fan.estimated_power_w <= MAX_FAN_W,
            "Fan {} power {} out of range",
            fan.name,
            fan.estimated_power_w
        );
        assert!(
            fan.max_rpm > 0.0,
            "Fan {} reports no maximum speed",
            fan.name
        );
    });
}

// ── Power estimation pure functions ──────────────────────────────────────────

#[test]
fn fan_power_cubic_model() {
    let mut smc = SmcConnection::open().unwrap();
    let fans = smc.read_fans();
    for fan in fans {
        if fan.max_rpm <= 0.0 {
            continue;
        }
        let ratio = (fan.actual_rpm / fan.max_rpm).clamp(0.0, 1.0);
        let expected = metrics::MAX_FAN_W * ratio.powi(3);
        let diff = (fan.estimated_power_w - expected).abs();
        assert!(
            diff < 1e-4,
            "fan model mismatch for {}: got {}, expected {}",
            fan.name,
            fan.estimated_power_w,
            expected
        );
    }
}

#[test]
fn audio_power_follows_its_model() {
    let sampler = metrics::Sampler::new(250);
    let a = snapshot_when(&sampler, "audio", |m| m.published.audio).audio;
    let effective_volume = if a.muted {
        0.0
    } else {
        a.volume_pct.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0
    };
    let expected = match (a.device_active, a.playing) {
        (false, _) => 0.0,
        (true, false) => metrics::AUDIO_IDLE_W,
        (true, true) => metrics::AUDIO_IDLE_W + effective_volume.powi(2) * metrics::MAX_SPEAKER_W,
    };
    let diff = (a.estimated_power_w - expected).abs();
    assert!(
        diff < 1e-4,
        "audio model mismatch: got {}, expected {}",
        a.estimated_power_w,
        expected
    );
}

#[test]
fn soc_compute_total_correct() {
    let mut soc = SocPower {
        cpu_w: 2.5,
        gpu_w: 1.0,
        ane_w: 0.1,
        dram_w: 0.5,
        gpu_sram_w: 0.05,
        ..Default::default()
    };
    soc.compute_total();
    let expected = 2.5 + 1.0 + 0.1 + 0.5 + 0.05;
    assert!((soc.total_w - expected).abs() < 1e-6);
}
