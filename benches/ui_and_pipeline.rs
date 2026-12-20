//! Deterministic, hardware-independent Criterion benchmarks for the UI, tree builder,
//! history compression, network endpoint parser, PTR normalizer, and SMA pipeline.
//!
//! Run quickly on every release or CI run:
//! `cargo bench --bench ui_and_pipeline -- --warm-up-time 1 --measurement-time 1`

#![forbid(unsafe_code)]

use criterion::{criterion_group, criterion_main, Criterion};
use macpow::app::App;
use macpow::io_counters::{normalize_ptr_hostname, parse_nettop_output};
use macpow::sma::TimeSma;
use macpow::types::{CpuCluster, CpuCore, Metrics, NetEndpoint, ProcessPower};
use macpow::ui::state::{MetricsSma, ProcessSlice, SessionState, SoftwareMode};
use macpow::ui::tree::{build_visible_rows, ViewConfig};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::collections::HashSet;
use std::hint::black_box;
use std::sync::Arc;

fn synthetic_500_proc_metrics(tick: u64) -> Metrics {
    let mut m = Metrics::default();
    m.dram_gb = 128;
    m.mem_used_gb = 84.0;
    m.sys_power_w = 24.5;
    m.soc.cpu_w = 9.2;
    m.soc.gpu_w = 4.1;
    m.soc.dram_w = 2.3;
    m.soc.fabric_w = 3.4;
    m.soc.ecpu_clusters = vec![CpuCluster {
        name: "ECluster".into(),
        total_w: 2.2,
        cores: (0..6)
            .map(|i| CpuCore {
                name: format!("ECPU_{i}"),
                watts: 0.35,
            })
            .collect(),
    }];
    m.soc.pcpu_cluster = CpuCluster {
        name: "PCluster".into(),
        total_w: 7.0,
        cores: (0..12)
            .map(|i| CpuCore {
                name: format!("PACC_{i}"),
                watts: 0.58,
            })
            .collect(),
    };
    m.soc.cores_estimated = true;
    m.soc.compute_total();
    m.all_procs_power_w = 11.4;
    m.all_procs_energy_mj = (tick as f64) * 2_800.0;

    let mut procs = Vec::with_capacity(500);
    for i in 0..500i32 {
        let pid = 1000 + i;
        let root_pid = 1000 + (i / 10) * 10;
        let active = i < 60;
        procs.push(ProcessPower {
            pid,
            ppid: if pid == root_pid { 1 } else { root_pid },
            group_root_pid: root_pid,
            group_root_name: format!("AppGroup{}", i / 10),
            name: if pid == root_pid {
                format!("AppGroup{}", i / 10)
            } else {
                format!("AppGroup{} Helper", i / 10)
            },
            context: format!("workspace-{} · Renderer", i % 5),
            window_count: u16::from(pid == root_pid),
            power_w: if active {
                0.18 + (i as f32) * 0.005
            } else {
                0.0
            },
            pcpu_power_w: if active { 0.12 } else { 0.0 },
            gpu_power_w: if active { 0.06 } else { 0.0 },
            energy_mj: (tick as f64) * if active { 55.0 } else { 0.2 },
            phys_mem_bytes: (32 + (i as u64 % 256)) * 1024 * 1024,
            disk_read_bps: if i % 7 == 0 { 65_536.0 } else { 0.0 },
            session_disk_read_bytes: if i % 7 == 0 { tick * 16_384 } else { 0 },
            net_rx_bps: if i < 20 { 32_768.0 } else { 0.0 },
            session_net_rx_bytes: if i < 20 { tick * 8_192 } else { 0 },
            net_endpoints: if i < 20 {
                vec![
                    NetEndpoint {
                        host: "github.com".into(),
                        rx_bps: 24_576.0,
                        tx_bps: 2_048.0,
                        session_rx_bytes: tick * 6_144,
                        session_tx_bytes: tick * 512,
                    },
                    NetEndpoint {
                        host: "apple.com".into(),
                        rx_bps: 8_192.0,
                        tx_bps: 512.0,
                        session_rx_bytes: tick * 2_048,
                        session_tx_bytes: tick * 128,
                    },
                ]
            } else {
                Vec::new()
            },
            wakeups_per_sec: if active { 45.0 } else { 0.5 },
            session_wakeups: tick * if active { 12 } else { 1 },
            alive: true,
            ..Default::default()
        });
    }
    m.top_processes = procs.iter().take(64).cloned().collect();
    m.process_candidates = Arc::new(procs);
    m
}

fn bench_ui_ingest(c: &mut Criterion) {
    let mut app = App::new(250);
    let mut tick = 1u64;
    let sample = synthetic_500_proc_metrics(1);
    app.ingest(sample);

    c.bench_function("ui_ingest_500_procs", |b| {
        b.iter(|| {
            tick += 1;
            let mut m = synthetic_500_proc_metrics(1);
            m.all_procs_energy_mj = (tick as f64) * 2_800.0;
            app.ingest(black_box(m));
        });
    });
}

fn bench_tree_all_modes(c: &mut Criterion) {
    let m = synthetic_500_proc_metrics(40);
    let mut session = SessionState::new();
    let mut sma = MetricsSma::new(0.0);
    let mut collapsed = HashSet::new();
    let pinned: [&'static str; 0] = [];
    session.ingest(&m, &mut sma, &pinned, &mut collapsed);

    c.bench_function("ui_build_visible_rows_5_modes", |b| {
        b.iter(|| {
            for mode in [
                SoftwareMode::Power,
                SoftwareMode::Memory,
                SoftwareMode::Disk,
                SoftwareMode::Network,
                SoftwareMode::Wakeups,
            ] {
                let cfg = ViewConfig {
                    sw_mode: mode,
                    proc_slice: ProcessSlice::Cumulative,
                    grouped: true,
                    quiet: false,
                    filter: "",
                    machine_name: "Apple M5 Max",
                    keep_pid: None,
                    keep_root_pid: None,
                };
                let (rows, _) =
                    build_visible_rows(&m, &sma, &mut session, &mut collapsed, &pinned, &cfg);
                black_box(rows.len());
            }
        });
    });
}

fn bench_render_retina_frame(c: &mut Criterion) {
    let mut app = App::new(250);
    for t in 1..=130 {
        app.ingest(synthetic_500_proc_metrics(t));
    }
    let mut term = Terminal::new(TestBackend::new(136, 48)).unwrap();

    c.bench_function("ui_render_retina_136x48", |b| {
        b.iter(|| {
            term.draw(|f| app.draw(f)).unwrap();
        });
    });
}

fn bench_net_and_sma(c: &mut Criterion) {
    let mut csv = String::from(",bytes_in,bytes_out,\n");
    for p in 0..200 {
        let pid = 2000 + p;
        csv.push_str(&format!("worker.{pid},{},{},\n", p * 4096, p * 1024));
        for s in 0..4 {
            csv.push_str(&format!(
                "tcp4 192.168.1.10:50{s:02}<->140.82.121.{}:443,{},{},\n",
                (p + s) % 250 + 1,
                1024 * (s + 1),
                256 * (s + 1)
            ));
        }
    }

    c.bench_function("nettop_csv_parse_800_sockets", |b| {
        b.iter(|| black_box(parse_nettop_output(black_box(&csv))));
    });

    let ptr_samples = [
        "ec2-54-239-28-85.compute-1.amazonaws.com.",
        "fra24s07-in-f4.1e100.net.",
        "server-18-66-122-31.ams54.r.cloudfront.net.",
        "lb-140-82-121-4-iad.github.com.",
        "17.253.144.10.in-addr.arpa.",
    ];
    c.bench_function("ptr_domain_normalize", |b| {
        b.iter(|| {
            for raw in ptr_samples {
                black_box(normalize_ptr_hostname(black_box(raw)));
            }
        });
    });

    // One sample every 250 ms of a clock of its own, as the sampler feeds
    // it: the 10 s window then holds 40 samples. Pushed with the real clock
    // instead, the millions of iterations of a benchmark all fall inside the
    // window, nothing is ever trimmed, and what gets measured is a walk over
    // a buffer that grows for as long as the benchmark runs.
    let mut sma = TimeSma::new(10.0);
    let mut v = 1.0f32;
    let mut at = std::time::Instant::now();
    c.bench_function("time_sma_sliding_window", |b| {
        b.iter(|| {
            v = (v * 1.013) % 50.0 + 0.5;
            at += std::time::Duration::from_millis(250);
            sma.push_at(at, black_box(v));
            black_box(sma.get());
        });
    });
}

criterion_group!(
    benches,
    bench_ui_ingest,
    bench_tree_all_modes,
    bench_render_retina_frame,
    bench_net_and_sma,
);
criterion_main!(benches);
