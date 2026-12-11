//! Calibrate the backlight model: step the built-in panel through several
//! brightness levels, read the whole-system power (SMC `PSTR`) and the panel's
//! live luminance at each, and fit `PSTR = idle + slope × nits`.
//!
//!   cargo run --release --example backlight_calibrate
//!
//! Turn off auto-brightness, quit busy apps and leave the Mac alone while it
//! runs (about two minutes). The brightness is restored at the end.

use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use macpow::metrics::{read_display_brightness, read_panel_nits};
use macpow::smc::SmcConnection;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
}

type SetBrightness = unsafe extern "C" fn(u32, f32) -> i32;

fn set_brightness_fn() -> SetBrightness {
    // SAFETY: NUL-terminated literals; the symbol is checked for null and has
    // the signature `int DisplayServicesSetBrightness(CGDirectDisplayID, float)`.
    unsafe {
        let h = libc::dlopen(
            c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices".as_ptr(),
            libc::RTLD_LAZY,
        );
        assert!(!h.is_null(), "DisplayServices not found");
        let sym = libc::dlsym(h, c"DisplayServicesSetBrightness".as_ptr());
        assert!(!sym.is_null(), "DisplayServicesSetBrightness not found");
        std::mem::transmute::<*mut libc::c_void, SetBrightness>(sym)
    }
}

fn set_brightness(f: SetBrightness, level: f32) {
    // SAFETY: plain integer and float arguments.
    let rc = unsafe { f(CGMainDisplayID(), level) };
    assert_eq!(rc, 0, "DisplayServicesSetBrightness failed: {rc}");
}

/// `"key"=number` from `ioreg -r -c AppleARMBacklight`, or a nested `"max"`.
fn ioreg_number(text: &str, key: &str, sub: Option<&str>) -> Option<f64> {
    let at = text.find(&format!("\"{key}\"="))? + key.len() + 3;
    let rest = &text[at..];
    let rest = match sub {
        Some(s) => &rest[rest.find(&format!("\"{s}\"="))? + s.len() + 3..],
        None => rest,
    };
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Levels dimmer than this are left out of the fit.
const MIN_FIT_NITS: f64 = 20.0;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn main() {
    let out = Command::new("ioreg")
        .args(["-r", "-c", "AppleARMBacklight", "-w0"])
        .output()
        .expect("ioreg");
    let reg = String::from_utf8_lossy(&out.stdout);
    let cal_ma = ioreg_number(&reg, "current-for-max-backlight", None).map(|ua| ua / 1000.0);
    let max_nits = ioreg_number(&reg, "BrightnessMilliNits", Some("max"))
        .map(|mn| (mn / 1000.0).round())
        .unwrap_or(1600.0);
    println!("calibrated max current: {cal_ma:?} mA, peak: {max_nits} nits");

    let set = set_brightness_fn();
    let original = read_display_brightness().expect("brightness unreadable");
    let mut smc = SmcConnection::open().expect("SMC open");
    println!(
        "original brightness: {:.3} (restored at the end)\n",
        original
    );

    let levels = [0.0f32, 0.25, 0.5, 0.75, 1.0];
    let mut order: Vec<f32> = Vec::new();
    for round in 0..3 {
        if round % 2 == 0 {
            order.extend(levels);
        } else {
            order.extend(levels.iter().rev());
        }
    }

    let settle = Duration::from_secs(3);
    let window = Duration::from_secs(6);
    let mut points: Vec<(f32, f64, f64)> = Vec::new(); // (level, nits, pstr)
    println!(
        "{:>6} {:>9} {:>9} {:>7}",
        "level", "nits", "PSTR W", "spread"
    );
    for &level in &order {
        set_brightness(set, level);
        sleep(settle);
        let (mut p, mut n) = (Vec::new(), Vec::new());
        let t0 = Instant::now();
        while t0.elapsed() < window {
            if let Some(w) = smc.read_f32_opt("PSTR") {
                p.push(w as f64);
            }
            if let Some(x) = read_panel_nits() {
                n.push(x as f64);
            }
            sleep(Duration::from_millis(200));
        }
        let (pm, nm) = (median(p.clone()), median(n));
        let spread = median(p.iter().map(|x| (x - pm).abs()).collect());
        println!("{level:>6.2} {nm:>9.1} {pm:>9.3} {spread:>7.3}");
        points.push((level, nm, pm));
    }
    set_brightness(set, original);

    // The level with the backlight off (0 nits) is the baseline. The dimmest
    // non-zero level is left out of the slope: the panel is still fading
    // there (its nits differ from run to run) and adds almost no power.
    let base = median(points.iter().filter(|p| p.1 < 0.5).map(|p| p.2).collect());
    let lit: Vec<_> = points.iter().filter(|p| p.1 >= MIN_FIT_NITS).collect();
    // Least squares for backlight W = c1 × nits + c2 × nits², through zero.
    let (mut s2, mut s3, mut s4, mut sy1, mut sy2) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for p in &lit {
        let (x, y) = (p.1, p.2 - base);
        s2 += x * x;
        s3 += x * x * x;
        s4 += x * x * x * x;
        sy1 += x * y;
        sy2 += x * x * y;
    }
    let det = s2 * s4 - s3 * s3;
    let c1 = (sy1 * s4 - sy2 * s3) / det;
    let c2 = (s2 * sy2 - s3 * sy1) / det;
    let fit = |n: f64| c1 * n + c2 * n * n;
    println!(
        "\nbaseline (backlight off): {base:.3} W; fit: {:.3} mW/nit × nits + {:.3} µW/nit² × nits²",
        c1 * 1000.0,
        c2 * 1e6
    );

    println!(
        "\n{:>6} {:>9} {:>11} {:>9}",
        "level", "nits", "backlight W", "fit W"
    );
    for &lvl in &levels {
        let pts: Vec<_> = points.iter().filter(|p| p.0 == lvl).collect();
        let nits = pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64;
        let meas = pts.iter().map(|p| p.2 - base).sum::<f64>() / pts.len() as f64;
        println!(
            "{lvl:>6.2} {nits:>9.1} {meas:>11.3} {:>9.3} {:>8.2} mW/nit",
            fit(nits),
            if nits > 0.5 {
                meas / nits * 1000.0
            } else {
                0.0
            }
        );
    }

    let linear_w = c1 * max_nits;
    println!(
        "\nat {max_nits} nits: {:.2} W ({linear_w:.2} W without the droop)",
        fit(max_nits)
    );
    println!("BACKLIGHT_DROOP = {:.3}", c2 * max_nits / c1);
    if let Some(ma) = cal_ma {
        println!("BACKLIGHT_VOLTAGE_V = {:.2} V", linear_w / (ma / 1000.0));
    }
}
