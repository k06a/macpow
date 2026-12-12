//! Calibrate the backlight model: step the built-in panel through several
//! brightness levels, read the whole-system power (SMC `PSTR`) and the panel's
//! live luminance at each, and fit the backlight power curve.
//!
//!   cargo run --release --example backlight_calibrate
//!
//! Turn off auto-brightness, quit busy apps and leave the Mac alone while it
//! runs (about two minutes). The brightness is restored at the end.
//!
//! Next to `PSTR` it logs `PBLR`, where the Mac has that key: on an M4
//! MacBook Pro it may be a direct reading of the backlight power, and the
//! last table compares it with the rise of `PSTR`.
//!
//!   cargo run --release --example backlight_calibrate -- --hold 30
//!
//! leaves the brightness alone and only logs `PSTR`, `PBLR` and the panel
//! level for 30 s: for a reading while HDR content plays.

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

/// Median and median absolute deviation of `v`; `None` for no samples.
fn median_spread(v: &[f64]) -> Option<(f64, f64)> {
    if v.is_empty() {
        return None;
    }
    let m = median(v.to_vec());
    Some((m, median(v.iter().map(|x| (x - m).abs()).collect())))
}

/// `PSTR`, `PBLR` and panel nits, sampled every 200 ms for `window`.
fn sample(smc: &mut SmcConnection, window: Duration) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let (mut p, mut b, mut n) = (Vec::new(), Vec::new(), Vec::new());
    let t0 = Instant::now();
    while t0.elapsed() < window {
        if let Some(w) = smc.read_f32_opt("PSTR") {
            p.push(w as f64);
        }
        if let Some(w) = smc.read_f32_opt("PBLR") {
            b.push(w as f64);
        }
        if let Some(x) = read_panel_nits() {
            n.push(x as f64);
        }
        sleep(Duration::from_millis(200));
    }
    (p, b, n)
}

/// `--hold SECS`: log without touching the brightness.
fn hold(secs: u64) {
    let mut smc = SmcConnection::open().expect("SMC open");
    let br = read_display_brightness().unwrap_or(f32::NAN);
    println!("holding for {secs} s at brightness {br:.3}, brightness untouched");
    let (p, b, n) = sample(&mut smc, Duration::from_secs(secs));
    let show = |name: &str, v: &[f64], unit: &str| match median_spread(v) {
        Some((m, sp)) => println!(
            "{name:>5}: median {m:.3} {unit}, spread {sp:.3}, min {:.3}, max {:.3} ({} samples)",
            v.iter().cloned().fold(f64::INFINITY, f64::min),
            v.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            v.len()
        ),
        None => println!("{name:>5}: no readings"),
    };
    show("PSTR", &p, "W");
    show("PBLR", &b, "W");
    show("nits", &n, "nits");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--hold") {
        let secs = args
            .get(i + 1)
            .and_then(|s| s.parse().ok())
            .expect("--hold SECS");
        hold(secs);
        return;
    }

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
    // (level, nits, PSTR, PBLR)
    let mut points: Vec<(f32, f64, f64, Option<f64>)> = Vec::new();
    println!(
        "{:>6} {:>9} {:>9} {:>7} {:>9} {:>7}",
        "level", "nits", "PSTR W", "spread", "PBLR W", "spread"
    );
    for &level in &order {
        set_brightness(set, level);
        sleep(settle);
        let (p, b, n) = sample(&mut smc, window);
        let (pm, spread) = median_spread(&p).expect("no PSTR readings");
        let nm = median(n);
        let pblr = median_spread(&b);
        match pblr {
            Some((bm, bs)) => {
                println!("{level:>6.2} {nm:>9.1} {pm:>9.3} {spread:>7.3} {bm:>9.3} {bs:>7.3}")
            }
            None => println!("{level:>6.2} {nm:>9.1} {pm:>9.3} {spread:>7.3} {:>9}", "-"),
        }
        points.push((level, nm, pm, pblr.map(|(m, _)| m)));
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

    // PBLR next to the rise of PSTR: a backlight sensor reads the same
    // change (and close to 0 W at 0 nits).
    if points.iter().all(|p| p.3.is_some()) {
        let pblr_base = median(
            points
                .iter()
                .filter(|p| p.1 < 0.5)
                .filter_map(|p| p.3)
                .collect(),
        );
        println!(
            "\nPBLR at 0 nits: {pblr_base:.3} W\n{:>6} {:>9} {:>10} {:>9} {:>10} {:>7}",
            "level", "nits", "PSTR rise", "PBLR", "PBLR rise", "ratio"
        );
        for &lvl in &levels {
            let pts: Vec<_> = points.iter().filter(|p| p.0 == lvl).collect();
            let k = pts.len() as f64;
            let nits = pts.iter().map(|p| p.1).sum::<f64>() / k;
            let rise = pts.iter().map(|p| p.2 - base).sum::<f64>() / k;
            let pblr = pts.iter().filter_map(|p| p.3).sum::<f64>() / k;
            let ratio = if rise > 0.2 {
                format!("{:.3}", (pblr - pblr_base) / rise)
            } else {
                "-".into()
            };
            println!(
                "{lvl:>6.2} {nits:>9.1} {rise:>10.3} {pblr:>9.3} {:>10.3} {ratio:>7}",
                pblr - pblr_base
            );
        }
        // Least squares PBLR = a + b × (PSTR − base) over every pass.
        let xs: Vec<f64> = points.iter().map(|p| p.2 - base).collect();
        let ys: Vec<f64> = points.iter().filter_map(|p| p.3).collect();
        let k = xs.len() as f64;
        let (mx, my) = (xs.iter().sum::<f64>() / k, ys.iter().sum::<f64>() / k);
        let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
        for (x, y) in xs.iter().zip(&ys) {
            sxy += (x - mx) * (y - my);
            sxx += (x - mx) * (x - mx);
            syy += (y - my) * (y - my);
        }
        let b = sxy / sxx;
        println!(
            "PBLR = {:.3} W + {b:.3} × PSTR rise   (R² = {:.3})",
            my - b * mx,
            sxy * sxy / (sxx * syy)
        );
    } else {
        println!("\nno PBLR on this Mac (or not on every pass)");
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
