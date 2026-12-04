#[cfg(not(target_os = "macos"))]
compile_error!("macpow supports macOS targets only.");

pub mod battery;
pub mod cf_utils;
pub mod clpc;
pub mod io_counters;
pub mod iokit_ffi;
pub mod ioreport;
pub mod metrics;
pub mod peripherals;
#[doc(hidden)]
pub use io_counters as powermetrics;
pub mod process_power;
pub mod process_utils;
pub mod sma;
pub mod smc;
pub mod topology;
pub mod types;
