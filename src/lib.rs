#[cfg(not(target_os = "macos"))]
compile_error!("macpow supports macOS targets only.");

#[cfg(feature = "cli")]
pub mod app;
pub mod battery;
pub mod cf_utils;
pub mod clpc;
pub mod diagnostics;
pub mod io_counters;
pub mod iokit_ffi;
pub mod ioreport;
pub mod metrics;
pub mod peripherals;
pub mod process_power;
pub mod process_utils;
pub mod run;
pub mod sma;
pub mod smc;
pub mod topology;
pub mod types;
#[cfg(feature = "cli")]
pub mod ui;
