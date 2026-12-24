use crate::battery;
use crate::cf_utils;
use crate::io_counters;
use crate::iokit_ffi::*;
use crate::ioreport::IOReportSampler;
use crate::peripherals;
use crate::smc::SmcConnection;
use crate::types::*;
use core_foundation_sys::dictionary::{CFDictionaryRef, CFMutableDictionaryRef};
use std::time::{Duration, Instant};

// ── Power estimation constants ───────────────────────────────────────────────

/// Max display power at 100% brightness (built-in Liquid Retina XDR)
pub const MAX_DISPLAY_W: f32 = 5.0;
/// Max keyboard backlight power at 100%
pub const MAX_KEYBOARD_W: f32 = 0.5;
/// Max single-fan power at full RPM (cubic model)
pub const MAX_FAN_W: f32 = 1.0;
/// Audio DAC/amp idle power when device is open
pub const AUDIO_IDLE_W: f32 = 0.05;
/// Max speaker power at full volume
pub const MAX_SPEAKER_W: f32 = 1.0;
/// BT peripheral power (keyboard, mouse, etc.)
pub const BT_PERIPHERAL_W: f32 = 0.01;
/// SSD idle power
pub const SSD_IDLE_W: f32 = 0.03;
/// SSD max active power under heavy I/O
pub const SSD_MAX_ACTIVE_W: f32 = 2.5;

// ── CoreGraphics for display ID ──────────────────────────────────────────────

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsBuiltin(display: u32) -> libc::boolean_t;
    fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetIOFlags(mode: CGDisplayModeRef) -> u32;
    fn CGDisplayScreenSize(display: u32) -> CGSize;
    fn CGDisplayCopyDisplayMode(display: u32) -> CGDisplayModeRef;
    fn CGDisplayCopyAllDisplayModes(
        display: u32,
        options: core_foundation_sys::dictionary::CFDictionaryRef,
    ) -> core_foundation_sys::array::CFArrayRef;
    fn CGDisplayModeGetRefreshRate(mode: CGDisplayModeRef) -> f64;
    fn CGDisplayModeRelease(mode: CGDisplayModeRef);
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut u32,
        display_count: *mut u32,
    ) -> i32;
    fn CGDisplayPixelsWide(display: u32) -> usize;
}

#[repr(C)]
struct CGDisplayMode {
    _private: [u8; 0],
}
type CGDisplayModeRef = *mut CGDisplayMode;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

/// Cached DisplayServices function pointer (loaded once via dlopen).
static DISPLAY_BRIGHTNESS_FN: std::sync::OnceLock<
    Option<unsafe extern "C" fn(u32, *mut f32) -> i32>,
> = std::sync::OnceLock::new();

/// CoreDisplay private API for reading the active Reference Mode (Display Preset).
/// These are not in any public header but exported as plain C from
/// `/System/Library/Frameworks/CoreDisplay.framework/CoreDisplay`.
type CoreDisplayGetActivePresetIndex = unsafe extern "C" fn(u32) -> i32;
type CoreDisplayCopyPreset = unsafe extern "C" fn(u32, i32) -> CFDictionaryRef;
static CD_GET_ACTIVE_PRESET_FN: std::sync::OnceLock<Option<CoreDisplayGetActivePresetIndex>> =
    std::sync::OnceLock::new();
static CD_COPY_PRESET_FN: std::sync::OnceLock<Option<CoreDisplayCopyPreset>> =
    std::sync::OnceLock::new();

const CORE_DISPLAY: &std::ffi::CStr =
    c"/System/Library/Frameworks/CoreDisplay.framework/CoreDisplay";
const DISPLAY_SERVICES: &std::ffi::CStr =
    c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices";

/// The function `symbol` of the system library at `library`, as a function
/// pointer of type `F`; `None` if the library or the symbol is missing.
/// The library stays loaded for the life of the process, so the pointer
/// never dangles.
///
/// # Safety
/// `F` must be an `extern "C"` function pointer type with the signature the
/// symbol really has. Nothing here can check that, and for these private
/// functions no header states it: a wrong `F` is undefined behaviour at the
/// first call.
unsafe fn load_system_fn<F: Copy>(library: &std::ffi::CStr, symbol: &std::ffi::CStr) -> Option<F> {
    // A function pointer and a data pointer are the same size on every
    // target macOS runs on; anything else for `F` is a mistake, caught here
    // at compile time rather than by reading past `sym` below.
    const {
        assert!(std::mem::size_of::<F>() == std::mem::size_of::<*mut libc::c_void>());
    }
    // SAFETY: both names are NUL-terminated `CStr`s.
    let sym = unsafe {
        let handle = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            return None;
        }
        libc::dlsym(handle, symbol.as_ptr())
    };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `F` is pointer-sized (asserted above) and, by this function's
    // contract, a function pointer type; `sym` is the non-null address of
    // that function.
    Some(unsafe { std::mem::transmute_copy::<*mut libc::c_void, F>(&sym) })
}

fn load_display_brightness_fn() -> Option<unsafe extern "C" fn(u32, *mut f32) -> i32> {
    // SAFETY: this private function has no header; the signature assumed,
    // `int DisplayServicesGetBrightness(CGDirectDisplayID, float *)`, is
    // borne out only by the levels it returns on the Macs macpow was run on.
    unsafe { load_system_fn(DISPLAY_SERVICES, c"DisplayServicesGetBrightness") }
}

/// Read current display brightness (0.0–1.0) via DisplayServices private framework.
pub fn read_display_brightness() -> Option<f32> {
    let get_brightness = (*DISPLAY_BRIGHTNESS_FN.get_or_init(load_display_brightness_fn))?;
    let mut br: f32 = 0.0;
    // SAFETY: `CGMainDisplayID` takes nothing; `get_brightness` gets a
    // display ID and a valid `float` to write the level into.
    let ret = unsafe { get_brightness(CGMainDisplayID(), &mut br) };
    (ret == 0).then(|| br.clamp(0.0, 1.0))
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceNameMatching(name: *const i8) -> *mut libc::c_void;
    fn IORegistryEntrySearchCFProperty(
        entry: u32,
        plane: *const i8,
        key: core_foundation_sys::string::CFStringRef,
        allocator: core_foundation_sys::base::CFAllocatorRef,
        options: u32,
    ) -> core_foundation_sys::base::CFTypeRef;
}

/// `kIORegistryIterateRecursively`: also search the entry's children.
const IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 1;

/// Decode a brightness level published by the framebuffer driver: nits in
/// 16.16 fixed point. 0 is a real reading (the panel is dark while the display
/// sleeps). A level the driver has not set is all-ones, which arrives here as
/// a negative number.
fn nits_from_fixed_16_16(raw: i64) -> Option<f32> {
    (raw >= 0).then(|| (raw as f64 / 65536.0) as f32)
}

/// Whether the main display is the Mac's own panel rather than an external
/// display.
fn main_display_is_builtin() -> bool {
    // SAFETY: both functions take and return plain integers and accept any
    // display ID, including one that is no longer online.
    unsafe { CGDisplayIsBuiltin(CGMainDisplayID()) != 0 }
}

/// Returns the logical pixel width of the widest connected display, or `0` when
/// headless / no active displays are available.
pub fn widest_active_display_px() -> usize {
    let mut ids = [0u32; 16];
    let mut count: u32 = 0;
    // SAFETY: `ids` has capacity `ids.len()` and `count` is a valid out-pointer;
    // `CGDisplayPixelsWide` takes a plain integer display ID.
    unsafe {
        if CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) == 0 {
            ids[..(count as usize).min(ids.len())]
                .iter()
                .map(|&d| CGDisplayPixelsWide(d))
                .max()
                .unwrap_or(0)
        } else {
            0
        }
    }
}

/// Luminance the built-in panel is driven at right now, in nits, as published
/// by its own framebuffer driver: the `IOMFBBrightnessLevel` property below
/// the `disp0` device node.
///
/// This is the only live source of real nits found so far: it follows the
/// slider and auto-brightness and is 0 while the display sleeps, whereas
/// AppleARMBacklight's `BrightnessMilliNits` kept one old value through all
/// of those changes.
///
/// `None` when the main display is not the built-in panel (the level of
/// `disp0` says nothing about an external display) or the driver does not
/// publish a level.
pub fn read_panel_nits() -> Option<f32> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;

    if !main_display_is_builtin() {
        return None;
    }
    // SAFETY: every pointer handed to IOKit is either a NUL-terminated
    // literal or a live CFString, and each result is checked before use.
    // Ownership follows the documented rules: IOServiceGetMatchingService
    // consumes the matching dictionary, the service port is released once,
    // and the property (Create rule) is released when `value` is dropped.
    unsafe {
        let matching = IOServiceNameMatching(b"disp0\0".as_ptr() as *const i8);
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return None;
        }
        // The property sits on the framebuffer, a child of `disp0` whose
        // class name differs between macOS releases, hence the search.
        let key = CFString::new("IOMFBBrightnessLevel");
        let value = IORegistryEntrySearchCFProperty(
            service,
            b"IOService\0".as_ptr() as *const i8,
            key.as_concrete_TypeRef(),
            std::ptr::null(),
            IO_REGISTRY_ITERATE_RECURSIVELY,
        );
        IOObjectRelease(service);
        if value.is_null() {
            return None;
        }
        let value = CFType::wrap_under_create_rule(value);
        nits_from_fixed_16_16(value.downcast::<CFNumber>()?.to_i64()?)
    }
}

/// Whether a reading of [`read_panel_nits`] is plausible for a panel whose
/// calibrated peak is `max_nits`: finite, not negative, and at most twice that
/// peak. The 16.16 decoding has been confirmed on one Mac only; should another
/// driver publish the level in other units, no number beats a wrong one. The
/// bound is loose on purpose, so that HDR content and panel-to-panel
/// calibration never trip it.
fn panel_nits_plausible(nits: f32, max_nits: f32) -> bool {
    nits.is_finite() && (0.0..=2.0 * max_nits).contains(&nits)
}

/// Classify the panel from its peak millinits into static SDR/HDR/XDR class.
/// Thresholds: ≤500 nits → SDR, 501–999 → HDR, ≥1000 → XDR (Apple flagship mini-LED).
pub fn classify_panel(max_nits: f32) -> PanelClass {
    if max_nits >= 1000.0 {
        PanelClass::Xdr
    } else if max_nits > 500.0 {
        PanelClass::Hdr
    } else {
        PanelClass::Sdr
    }
}

/// Current refresh rate of the main display in Hz.
/// Returns 0.0 if unavailable. Used to tag the display label as 60Hz / 120Hz
/// or "ProMotion" when the panel supports variable refresh.
pub fn read_display_refresh_hz() -> f32 {
    // SAFETY: `CGDisplayCopyDisplayMode` returns null or a mode we own (Copy
    // rule); it is null-checked, read once, and released once.
    unsafe {
        let display = CGMainDisplayID();
        let mode = CGDisplayCopyDisplayMode(display);
        if mode.is_null() {
            return 0.0;
        }
        let hz = CGDisplayModeGetRefreshRate(mode) as f32;
        CGDisplayModeRelease(mode);
        hz
    }
}

/// `kDisplayModeNativeFlag` (IOKit/graphics/IOGraphicsTypes.h): the mode maps
/// one-to-one onto the panel's own pixel grid.
const DISPLAY_MODE_NATIVE_FLAG: u32 = 0x0200_0000;

/// Pixel size and IOKit flags of one display mode.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ModePixels {
    width: u32,
    height: u32,
    io_flags: u32,
}

impl ModePixels {
    fn is_native(&self) -> bool {
        self.io_flags & DISPLAY_MODE_NATIVE_FLAG != 0
    }

    /// # Safety
    /// `mode` must be null or point to a live display mode.
    unsafe fn read(mode: CGDisplayModeRef) -> Self {
        // SAFETY: the getters only read the mode, which the caller keeps
        // alive for the call, and all three are declared to accept null.
        unsafe {
            ModePixels {
                width: CGDisplayModeGetPixelWidth(mode) as u32,
                height: CGDisplayModeGetPixelHeight(mode) as u32,
                io_flags: CGDisplayModeGetIOFlags(mode),
            }
        }
    }
}

/// Pick the panel's own pixel grid out of a display's modes.
///
/// A mode's pixel size is the size its frame is rendered at. That is the
/// panel's size only in the modes the driver flags as native; every scaled
/// mode is rendered at another size and resampled to the panel. On a
/// 3024 x 1964 panel the "More Space" mode renders 3600 x 2338 and a
/// larger-text mode 2294 x 1490, so the current mode alone cannot be trusted.
///
/// The current mode is taken when it is flagged native. Otherwise the first
/// flagged mode of the display is, and `all_modes` is only asked for in that
/// case, because listing the modes costs more than reading one. A display
/// that flags no mode at all falls back to the current mode's size, the best
/// that is known about it.
fn native_pixel_size(
    current: Option<ModePixels>,
    all_modes: impl FnOnce() -> Vec<ModePixels>,
) -> Option<(u32, u32)> {
    current
        .filter(ModePixels::is_native)
        .or_else(|| all_modes().into_iter().find(ModePixels::is_native))
        .or(current)
        .map(|mode| (mode.width, mode.height))
}

/// Every mode the main display offers.
fn read_all_display_modes() -> Vec<ModePixels> {
    // SAFETY: `CGDisplayCopyAllDisplayModes` returns null or an array we own
    // (Copy rule), released exactly once below. Its elements are display
    // modes that stay alive as long as the array does.
    unsafe {
        let modes = CGDisplayCopyAllDisplayModes(CGMainDisplayID(), std::ptr::null());
        if modes.is_null() {
            return Vec::new();
        }
        let all = (0..core_foundation_sys::array::CFArrayGetCount(modes))
            .map(|i| {
                let mode = core_foundation_sys::array::CFArrayGetValueAtIndex(modes, i);
                ModePixels::read(mode as CGDisplayModeRef)
            })
            .collect();
        cf_utils::cf_release(modes as _);
        all
    }
}

/// Width and height of the main display's panel in physical pixels
/// (3024 x 1964 on a 14" MacBook Pro), whatever scaling the user has chosen:
/// see [`native_pixel_size`]. This is the "Resolution" that `system_profiler`
/// prints for an Apple panel.
///
/// `CGDisplayPixelsWide/High` must not be used for this: despite the name they
/// return the current mode's size in points, which on a HiDPI ("Retina") mode
/// is half the pixel size in each direction (1512 x 982 on the same panel).
///
/// `None` if the display has neither a current mode nor a native one.
pub fn read_display_native_pixel_size() -> Option<(u32, u32)> {
    // SAFETY: `CGDisplayCopyDisplayMode` returns either null or a mode we own
    // (Copy rule). It is null-checked, only read while we hold it, and
    // released exactly once.
    let current = unsafe {
        let mode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if mode.is_null() {
            None
        } else {
            let pixels = ModePixels::read(mode);
            CGDisplayModeRelease(mode);
            Some(pixels)
        }
    };
    native_pixel_size(current, read_all_display_modes)
}

/// Detect ProMotion support by checking if any available display mode reports a
/// refresh rate above 119 Hz (M1 Pro/Max and newer XDR notebooks). Cached at
/// startup since panel hardware doesn't change at runtime.
pub fn read_supports_promotion() -> bool {
    // SAFETY: `CGDisplayCopyAllDisplayModes` returns null or an array we own
    // (Copy rule), released once after the loop. It is indexed below its own
    // count, and its elements are display modes that live as long as it does.
    unsafe {
        let display = CGMainDisplayID();
        let arr = CGDisplayCopyAllDisplayModes(display, std::ptr::null());
        if arr.is_null() {
            return false;
        }
        let count = core_foundation_sys::array::CFArrayGetCount(arr);
        let mut found = false;
        for i in 0..count {
            let mode =
                core_foundation_sys::array::CFArrayGetValueAtIndex(arr, i) as CGDisplayModeRef;
            if !mode.is_null() && CGDisplayModeGetRefreshRate(mode) >= 119.0 {
                found = true;
                break;
            }
        }
        cf_utils::cf_release(arr as _);
        found
    }
}

/// Information about the active CoreDisplay Reference Mode (a.k.a. "Display
/// Preset" in System Settings → Displays). This is the **dynamic** display mode
/// the user has chosen, e.g. "Apple Display (P3-600 nits)", "HDR Video
/// (P3-ST 2084)", "Photography (P3-D65)". Values reflect the current preset and
/// update without process restart when the user switches modes.
#[derive(Clone, Debug, Default)]
pub struct DisplayPreset {
    pub name: String,
    pub max_sdr_nits: f32,
    pub max_hdr_nits: f32,
    pub max_edr_headroom: f32,
}

/// Query the active Reference Mode via CoreDisplay private API.
/// Returns `None` if the framework or symbols can't be loaded (highly unlikely
/// on Apple Silicon Macs, but kept defensive).
pub fn read_display_preset() -> Option<DisplayPreset> {
    // These two private functions have no header. Their signatures
    // (`CoreDisplayGetActivePresetIndex`, `CoreDisplayCopyPreset`) are
    // assumed, and borne out only by what the calls return on the Macs
    // macpow was run on: a small index, and a dictionary with the `Preset*`
    // keys read below.
    let get_idx = (*CD_GET_ACTIVE_PRESET_FN.get_or_init(|| {
        // SAFETY: the type asked for is the signature assumed above.
        unsafe { load_system_fn(CORE_DISPLAY, c"CoreDisplay_Display_GetActivePresetIndex") }
    }))?;
    let copy_preset = (*CD_COPY_PRESET_FN.get_or_init(|| {
        // SAFETY: the type asked for is the signature assumed above.
        unsafe { load_system_fn(CORE_DISPLAY, c"CoreDisplay_Display_CopyPreset") }
    }))?;
    // SAFETY: `copy_preset` returns null or a dictionary we own (Copy rule):
    // it is null-checked, read through the type-checking `cf_utils` getters,
    // and released once, after the last read.
    unsafe {
        let display = CGMainDisplayID();
        let idx = get_idx(display);
        if idx < 0 {
            return None;
        }
        let dict = copy_preset(display, idx);
        if dict.is_null() {
            return None;
        }
        let name = cf_utils::cfdict_get_string(dict, "PresetName").unwrap_or_default();
        let max_sdr_nits =
            cf_utils::cfdict_get_f64(dict, "PresetMaxSDRLuminance").unwrap_or(0.0) as f32;
        let max_hdr_nits =
            cf_utils::cfdict_get_f64(dict, "PresetMaxHDRLuminance").unwrap_or(0.0) as f32;
        let max_edr_headroom = cf_utils::cfdict_get_f64(dict, "PresetHostMaxPotentialEDRHeadroom")
            .unwrap_or(0.0) as f32;
        cf_utils::cf_release(dict as _);
        Some(DisplayPreset {
            name,
            max_sdr_nits,
            max_hdr_nits,
            max_edr_headroom,
        })
    }
}

/// Read max display nits from AppleARMBacklight (static, read once).
fn read_display_max_nits() -> f32 {
    // SAFETY: `IOServiceGetMatchingServices` consumes `matching`; the
    // iterator and the service from it are each released once, on every
    // path. The properties dictionary is owned here and released on every
    // path after it was created; the nested dictionaries are borrowed from
    // it and read (type-checked by `cf_utils`) only before that.
    unsafe {
        let matching = IOServiceMatching(b"AppleARMBacklight\0".as_ptr() as *const i8);
        if matching.is_null() {
            return 500.0;
        }
        let mut iter: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
            return 500.0;
        }
        let service = IOIteratorNext(iter);
        if service == 0 {
            IOObjectRelease(iter);
            return 500.0;
        }

        let mut props = std::ptr::null_mut();
        let kr = IORegistryEntryCreateCFProperties(service, &mut props, std::ptr::null(), 0);
        IOObjectRelease(service);
        IOObjectRelease(iter);
        if kr != 0 || props.is_null() {
            return 500.0;
        }

        let dict = props as core_foundation_sys::dictionary::CFDictionaryRef;
        let params = cf_utils::cfdict_get(dict, "IODisplayParameters");
        if params.is_null() {
            cf_utils::cf_release(props as _);
            return 500.0;
        }
        let mn = cf_utils::cfdict_get(params as _, "BrightnessMilliNits");
        if mn.is_null() {
            cf_utils::cf_release(props as _);
            return 500.0;
        }
        let max = cf_utils::cfdict_get_i64(mn as _, "max").unwrap_or(500_000);
        cf_utils::cf_release(props as _);

        (max as f32 / 1000.0).max(1.0)
    }
}

/// SMC keys of the display backlight's power, the first one a Mac has wins:
/// `PBwo` on MacBook Neo, `PDBR` on earlier XDR MacBook Pros and M5 Pro/Max,
/// `PBLR` on an M4 MacBook Pro (Mac16,1), which has neither of the others.
///
/// `PBLR` was checked on that Mac at 720 nits with the screen full white and
/// full black: `PSTR` 10.99 / 2.56 W, `PBLR` 8.30 / 0.33 W. It follows 95 % of
/// the change of the whole system's power, the local dimming of the mini-LED
/// backlight included, which the brightness model cannot see (one figure
/// for both), with a spread of 0.002 W against 0.1 W for `PSTR`. Stepping the
/// brightness from 0 to 720 nits (`examples/backlight_calibrate.rs`) gave
/// `PBLR` = 0.195 W + 0.947 × the rise of `PSTR` (R² 0.999); it reads 0.28 W
/// with the backlight off. HDR video against SDR video at full brightness
/// raised `PSTR` by 5.68 W and `PBLR` by 5.71 W (medians of 30 s), up to
/// 12.7 W, while the panel level read 1600 nits throughout.
///
/// An M1 MacBook Air (MacBookAir10,1) has `PBLR` too, but there it reads 0 at
/// every brightness: see [`read_backlight`].
pub const BACKLIGHT_KEYS: [&str; 3] = ["PBwo", "PDBR", "PBLR"];

/// The display backlight's power from the first of [`BACKLIGHT_KEYS`] that
/// works on this Mac: `None` when it has no such sensor, `Some(None)` when it
/// has one and this read failed. `read` answers the same way for one key.
///
/// `PBLR` counts as a sensor only once it has read above zero, which
/// `pblr_live` remembers: on an M1 MacBook Air the key is there and always 0,
/// while on an M4 MacBook Pro it reads 0.28 W even with the backlight off.
fn read_backlight(
    mut read: impl FnMut(&str) -> Option<Option<f32>>,
    pblr_live: &mut bool,
) -> Option<Option<f32>> {
    BACKLIGHT_KEYS.iter().find_map(|&key| {
        let watts = read(key)?;
        if key == "PBLR" {
            *pblr_live |= watts.is_some_and(|w| w > 0.0);
            if !*pblr_live {
                return None;
            }
        }
        Some(watts)
    })
}

/// Effective backlight voltage: what the system draws per ampere of
/// backlight current, so that `current-for-max-backlight` × this is the power
/// at the calibrated peak, and the model is linear in between. macOS does not
/// publish it, so it is fitted, and it includes the boost converter's losses,
/// which is what the backlight costs.
///
/// Fitted on an M4 MacBook Pro (XDR, `current-for-max-backlight` 904383 µA,
/// peak 1600 nits) with `examples/backlight_calibrate.rs`, battery dimming
/// off: `PSTR` medians above the level with the backlight off (0 nits), in
/// two runs with different content on the screen:
///
/// | nits  | run 4   | run 5   | model   |
/// |-------|---------|---------|---------|
/// | 168   | 1.512 W | 1.095 W | 1.453 W |
/// | 347.8 | 3.296 W | 2.492 W | 3.008 W |
/// | 720   | 7.532 W | 5.103 W | 6.227 W |
///
/// A line through zero fits both (8.65 mW/nit, 15.3 V). It is a rough
/// figure: the mini-LED backlight dims its zones by what is on the screen, so
/// at 720 nits the same Mac drew 8.6 W for a full white screen and 0.2 W for a
/// full black one, and the two runs differ by a third. A curve fitted to one
/// run (power rising faster than luminance) did not hold in the next one.
/// Above 720 nits (HDR) the model says 13.8 W at 1600 nits, where that Mac's
/// sensor read 6–12.7 W during HDR video. The value before, a flat 6 V, was a
/// guess and read about a third of the real power.
pub const BACKLIGHT_VOLTAGE_V: f32 = 15.3;

/// [`BACKLIGHT_VOLTAGE_V`] for the LCD panels that are not XDR.
///
/// Fitted the same way on an M1 MacBook Air (MacBookAir10,1, peak 420 nits),
/// three passes per level. Its `current-for-max-backlight` is the same
/// 904383 µA as the M4 MacBook Pro's, so the voltage has to tell the panels
/// apart:
///
/// | nits  | measured | model   |
/// |-------|----------|---------|
/// | 18.5  | 0.170 W  | 0.197 W |
/// | 140.2 | 1.406 W  | 1.494 W |
/// | 242.9 | 2.490 W  | 2.589 W |
/// | 420   | 4.570 W  | 4.477 W |
pub const BACKLIGHT_VOLTAGE_LCD_V: f32 = 4.95;

/// The effective backlight voltage for a panel whose calibrated peak is
/// `max_nits`.
fn backlight_voltage_v(max_nits: f32) -> f32 {
    match classify_panel(max_nits) {
        PanelClass::Xdr => BACKLIGHT_VOLTAGE_V,
        _ => BACKLIGHT_VOLTAGE_LCD_V,
    }
}

/// Backlight power with "Slightly dim the display on battery" in effect, as
/// a fraction of the power at the same panel level without it. The dimming
/// happens after the level the panel reports (`IOMFBBrightnessLevel` reads the
/// same nits either way), so the nits cannot show it. Measured on the M4
/// MacBook Pro of [`BACKLIGHT_VOLTAGE_V`]: 0.944, 0.941 and 0.934 of the
/// undimmed power at 168, 347.8 and 720 nits.
pub const BATTERY_DIM_FACTOR: f32 = 0.94;

/// Whether "Slightly dim the display on battery" is on: `ReduceBrightness`
/// (`pmset` `lessbright`) in the battery profile of the Energy Saver settings.
/// `None` when the settings cannot be read or have no such key.
pub fn read_battery_dim_enabled() -> Option<bool> {
    // SAFETY: the preferences are owned here (Create rule), checked for null
    // and released once after the last read; the nested dictionary is read
    // only while they are alive, and the getters check the value types.
    unsafe {
        let prefs = IOPMCopyPMPreferences();
        if prefs.is_null() {
            return None;
        }
        let enabled = cf_utils::cfdict_get_dict(prefs as _, "Battery Power").and_then(|d| {
            cf_utils::cfdict_get_i64(d, "ReduceBrightness")
                .map(|v| v != 0)
                .or_else(|| cf_utils::cfdict_get_bool(d, "ReduceBrightness"))
        });
        cf_utils::cf_release(prefs as _);
        enabled
    }
}

/// Modelled backlight power, in watts, for a Mac without an SMC backlight
/// sensor.
///
/// The backlight current is taken to follow the panel's luminance, so the
/// first choice is the level the panel is driven at (`panel_nits`, from
/// [`read_panel_nits`]) as a fraction of its calibrated peak `max_nits`, and
/// the power at that fraction of the calibrated maximum current (`cal_max_ma`
/// through [`BACKLIGHT_VOLTAGE_V`], or [`BACKLIGHT_VOLTAGE_LCD_V`] for a panel
/// that is not XDR; a fraction of
/// [`MAX_DISPLAY_W`] without a calibration). It follows the slider and
/// auto-brightness and is 0 W while the display sleeps.
///
/// AppleARMBacklight's `BrightnessMicroAmps` comes only after it: on an M4
/// MacBook Pro it kept `value`=3199 of `max`=13799 at every brightness from
/// the minimum to the maximum (while the panel went from 1.7 to 360 nits), so
/// the model read one figure throughout (1.258 W at the voltage of then). It
/// is still the best there is when the panel level is unknown (an external
/// main display); the brightness setting times [`MAX_DISPLAY_W`] is the last
/// resort.
///
/// `battery_dimmed`: "Slightly dim the display on battery" is on and the Mac
/// runs on its battery. It scales the panel-level figure by
/// [`BATTERY_DIM_FACTOR`], since the panel level does not show the dimming;
/// a backlight current would show it, so the other paths ignore it.
fn backlight_estimate_w(
    panel_nits: Option<f32>,
    max_nits: f32,
    backlight_current: Option<(i64, i64)>,
    cal_max_ma: f32,
    brightness: f32,
    battery_dimmed: bool,
) -> f32 {
    let calibrated_w =
        (cal_max_ma > 0.0).then(|| cal_max_ma / 1000.0 * backlight_voltage_v(max_nits));
    if let Some(nits) = panel_nits.filter(|_| max_nits > 0.0) {
        let frac = (nits / max_nits).clamp(0.0, 1.0);
        let dim = if battery_dimmed {
            BATTERY_DIM_FACTOR
        } else {
            1.0
        };
        return dim * frac * calibrated_w.unwrap_or(MAX_DISPLAY_W);
    }
    match (backlight_current, calibrated_w) {
        (Some((cur_ua, max_ua)), Some(full_w)) if max_ua > 0 => {
            (cur_ua as f32 / max_ua as f32).clamp(0.0, 1.0) * full_w
        }
        _ => brightness * MAX_DISPLAY_W,
    }
}

/// Read backlight calibration: max current in mA (static, read once).
fn read_backlight_max_current_ma() -> f32 {
    // SAFETY: as in `read_display_max_nits`: the iterator, the service and
    // the properties dictionary are each released once on every path, and
    // the nested dictionary is read only while the properties are alive.
    unsafe {
        let matching = IOServiceMatching(b"AppleARMBacklight\0".as_ptr() as *const i8);
        if matching.is_null() {
            return 0.0;
        }
        let mut iter: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
            return 0.0;
        }
        let service = IOIteratorNext(iter);
        if service == 0 {
            IOObjectRelease(iter);
            return 0.0;
        }

        let mut props = std::ptr::null_mut();
        let kr = IORegistryEntryCreateCFProperties(service, &mut props, std::ptr::null(), 0);
        IOObjectRelease(service);
        IOObjectRelease(iter);
        if kr != 0 || props.is_null() {
            return 0.0;
        }

        let dict = props as core_foundation_sys::dictionary::CFDictionaryRef;
        let cal = cf_utils::cfdict_get(dict, "backlight-calibration-parameters");
        let max_ua = if !cal.is_null() {
            cf_utils::cfdict_get_i64(cal as _, "current-for-max-backlight").unwrap_or(0)
        } else {
            0
        };
        cf_utils::cf_release(props as _);

        max_ua as f32 / 1000.0
    }
}

/// Read current BrightnessMicroAmps from AppleARMBacklight IODisplayParameters.
/// Returns (current_ua, max_ua) or None if unavailable.
pub fn read_backlight_current() -> Option<(i64, i64)> {
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;

    // SAFETY: `IOServiceGetMatchingService` consumes `matching`; the service
    // is released once. `key` outlives the call it is passed to. The property
    // is owned here (Create rule) and released once after the last read; its
    // type is not assumed: the `cf_utils` getters check that it and the
    // nested value are dictionaries.
    unsafe {
        let matching = IOServiceMatching(b"AppleARMBacklight\0".as_ptr() as *const i8);
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return None;
        }

        let key = CFString::new("IODisplayParameters");
        let params = IORegistryEntryCreateCFProperty(
            service,
            key.as_concrete_TypeRef(),
            std::ptr::null(),
            0,
        );
        IOObjectRelease(service);
        if params.is_null() {
            return None;
        }

        let ua = cf_utils::cfdict_get(params as _, "BrightnessMicroAmps");
        let (cur, max) = if !ua.is_null() {
            (
                cf_utils::cfdict_get_i64(ua as _, "value").unwrap_or(0),
                cf_utils::cfdict_get_i64(ua as _, "max").unwrap_or(0),
            )
        } else {
            (0, 0)
        };
        cf_utils::cf_release(params);

        (max > 0).then_some((cur, max))
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;

    fn assert_nits(actual: Option<f32>, expected: f32) {
        let actual = actual.expect("a value, got None");
        assert!(
            (actual - expected).abs() < 0.01,
            "{actual} nits, expected {expected}"
        );
    }

    #[test]
    fn framebuffer_level_decodes_from_16_16_fixed_point() {
        // Registry values of an M5 Max MacBook Pro at 73 % and 100 % slider.
        assert_nits(nits_from_fixed_16_16(12_126_980), 185.04);
        assert_nits(nits_from_fixed_16_16(23_592_960), 360.0);
        // The unused external framebuffers of the same machine read 1 nit.
        assert_nits(nits_from_fixed_16_16(65_536), 1.0);
        // Display asleep: a real reading of darkness, not a missing one.
        assert_eq!(nits_from_fixed_16_16(0), Some(0.0));
        // Unset levels are published as u64::MAX.
        assert_eq!(nits_from_fixed_16_16(u64::MAX as i64), None);
    }

    /// Calibrated peak of the XDR panel of an M5 Max MacBook Pro:
    /// `BrightnessMilliNits.max` = 1599999.
    const XDR_MAX_NITS: f32 = 1600.0;

    #[test]
    fn plausible_panel_readings_are_kept() {
        // Dark (display asleep), the external framebuffers' 1 nit, a reading
        // of that Mac, its SDR cap, its peak, and the bound itself.
        for nits in [0.0, 1.0, 111.79, 600.0, 1600.0, 3200.0] {
            assert!(panel_nits_plausible(nits, XDR_MAX_NITS), "{nits}");
        }
    }

    #[test]
    fn implausible_panel_readings_are_dropped() {
        for nits in [
            -1.0,
            3200.5,
            // That Mac's 111.79 nits, had a driver published millinits.
            111_790.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ] {
            assert!(!panel_nits_plausible(nits, XDR_MAX_NITS), "{nits}");
        }
        // The bound follows the panel: twice 500 nits for a 500-nit panel.
        assert!(panel_nits_plausible(1000.0, 500.0));
        assert!(!panel_nits_plausible(1000.5, 500.0));
    }

    fn assert_watts(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "{actual} W, expected {expected}"
        );
    }

    /// `current-for-max-backlight` of an M4 MacBook Pro (904383 µA), in mA.
    const M4_CAL_MAX_MA: f32 = 904.383;
    const M4_STALE_MICROAMPS: Option<(i64, i64)> = Some((3199, 13799));

    /// The model's power at `nits` on that Mac's panel, with or without
    /// "Slightly dim the display on battery" in effect.
    fn m4_w(nits: f32, dimmed: bool) -> f32 {
        backlight_estimate_w(Some(nits), XDR_MAX_NITS, None, M4_CAL_MAX_MA, 0.5, dimmed)
    }

    #[test]
    fn backlight_model_follows_the_panel_not_the_stale_current() {
        // That Mac's panel at the minimum, 50 % and maximum slider: the stale
        // current gave one figure (1.258 W at the old 6 V) at all three.
        for (nits, br) in [(1.656, 0.09), (168.0, 0.5), (360.0, 1.0)] {
            assert_watts(
                backlight_estimate_w(
                    Some(nits),
                    XDR_MAX_NITS,
                    M4_STALE_MICROAMPS,
                    M4_CAL_MAX_MA,
                    br,
                    false,
                ),
                m4_w(nits, false),
            );
        }
        assert!(m4_w(1.656, false) < m4_w(168.0, false));
        assert!(m4_w(168.0, false) < m4_w(360.0, false));
        // Display asleep: dark is 0 W.
        assert_watts(m4_w(0.0, false), 0.0);
        // HDR above the calibrated peak does not go past full current.
        assert_watts(m4_w(3000.0, false), m4_w(XDR_MAX_NITS, false));
        assert_watts(
            m4_w(XDR_MAX_NITS, false),
            M4_CAL_MAX_MA / 1000.0 * BACKLIGHT_VOLTAGE_V,
        );
    }

    #[test]
    fn backlight_model_is_linear_and_within_the_m4_runs() {
        // Backlight power that Mac measured in two runs with the battery
        // dimming off and different content on the screen: the line lies
        // between them at every level.
        for (nits, low_w, high_w) in [
            (168.0, 1.095, 1.512),
            (347.8, 2.492, 3.296),
            (720.0, 5.103, 7.532),
        ] {
            let w = m4_w(nits, false);
            assert!(
                (low_w..=high_w).contains(&w),
                "{nits} nits: {w} W, measured {low_w}–{high_w} W"
            );
        }
        assert_watts(m4_w(720.0, false), 2.0 * m4_w(360.0, false));
    }

    #[test]
    fn backlight_model_fits_the_m1_air() {
        // What that Mac measured (PSTR above the level with the backlight
        // off, mean of three passes).
        for (nits, measured_w) in [(140.2, 1.406), (242.9, 2.490), (420.0, 4.570)] {
            let w = backlight_estimate_w(Some(nits), 420.0, None, 904.383, 0.5, false);
            assert!(
                (w / measured_w - 1.0).abs() < 0.07,
                "{nits} nits: {w} W, measured {measured_w} W"
            );
        }
    }

    #[test]
    fn a_pblr_that_always_reads_zero_is_not_a_sensor() {
        let only_pblr = |w: Option<f32>| move |key: &str| (key == "PBLR").then_some(w);
        // M1 MacBook Air: the key is there and reads 0.
        let mut live = false;
        assert_eq!(read_backlight(only_pblr(Some(0.0)), &mut live), None);
        assert_eq!(read_backlight(only_pblr(None), &mut live), None);
        // M4 MacBook Pro: once it has read a power, it stays a sensor.
        for w in [Some(0.28), Some(0.0), None] {
            assert_eq!(read_backlight(only_pblr(w), &mut live), Some(w));
        }
        // The other keys are measured at 0 W too, and come first.
        let pdbr = |key: &str| (key != "PBwo").then_some(Some(0.0));
        assert_eq!(read_backlight(pdbr, &mut false), Some(Some(0.0)));
        assert_eq!(read_backlight(|_| None, &mut false), None);
    }

    #[test]
    fn battery_dimming_scales_only_the_panel_level_model() {
        assert_watts(m4_w(347.8, true), BATTERY_DIM_FACTOR * m4_w(347.8, false));
        // A backlight current or the slider would show the dimming already.
        for current in [M4_STALE_MICROAMPS, None] {
            assert_watts(
                backlight_estimate_w(None, XDR_MAX_NITS, current, M4_CAL_MAX_MA, 0.5, true),
                backlight_estimate_w(None, XDR_MAX_NITS, current, M4_CAL_MAX_MA, 0.5, false),
            );
        }
    }

    #[test]
    fn backlight_model_without_the_panel_level() {
        // An external main display: the current, then the slider.
        let frac = 3199.0 / 13799.0;
        assert_watts(
            backlight_estimate_w(
                None,
                XDR_MAX_NITS,
                M4_STALE_MICROAMPS,
                M4_CAL_MAX_MA,
                0.5,
                false,
            ),
            frac * M4_CAL_MAX_MA / 1000.0 * BACKLIGHT_VOLTAGE_V,
        );
        assert_watts(
            backlight_estimate_w(None, XDR_MAX_NITS, None, M4_CAL_MAX_MA, 0.5, false),
            0.5 * MAX_DISPLAY_W,
        );
        // No calibration: the panel fraction of MAX_DISPLAY_W.
        assert_watts(
            backlight_estimate_w(Some(400.0), XDR_MAX_NITS, None, 0.0, 0.5, false),
            0.25 * MAX_DISPLAY_W,
        );
    }

    // IO flags as CoreGraphics reports them on a 14" MacBook Pro (M5 Max):
    // valid + safe, plus the native bit on the modes that match the panel,
    // plus the default bit on the mode macOS picks out of the box.
    const SCALED: u32 = 0x0000_0003;
    const NATIVE: u32 = 0x0200_0003;
    const NATIVE_DEFAULT: u32 = 0x0200_0007;

    fn mode(width: u32, height: u32, io_flags: u32) -> ModePixels {
        ModePixels {
            width,
            height,
            io_flags,
        }
    }

    /// Pixel sizes of that Mac's mode list (`CGDisplayCopyAllDisplayModes`
    /// with no options), one entry per size, in the order it is returned.
    fn macbook_pro_14_modes() -> Vec<ModePixels> {
        vec![
            mode(1920, 1200, SCALED),
            mode(2048, 1330, SCALED),
            mode(2294, 1490, SCALED),
            mode(2560, 1600, SCALED),
            mode(2704, 1756, SCALED),
            mode(3024, 1890, SCALED),
            mode(3024, 1964, NATIVE),
        ]
    }

    #[test]
    fn native_current_mode_is_the_panel_size() {
        // Default scaling: 1512 x 982 points rendered at 3024 x 1964. The
        // mode list is not needed and must not be fetched.
        let current = mode(3024, 1964, NATIVE_DEFAULT);
        assert_eq!(
            native_pixel_size(Some(current), || panic!("mode list was fetched")),
            Some((3024, 1964))
        );
    }

    #[test]
    fn scaled_current_mode_yields_the_native_mode_of_the_list() {
        // "More Space": 1800 x 1169 points rendered at 3600 x 2338 and
        // resampled to the panel. Reporting the rendered size would describe
        // a panel that does not exist.
        let more_space = mode(3600, 2338, SCALED);
        assert_eq!(
            native_pixel_size(Some(more_space), macbook_pro_14_modes),
            Some((3024, 1964))
        );
        // The same from the other side: 1147 x 745 points at 2294 x 1490.
        let larger_text = mode(2294, 1490, SCALED);
        assert_eq!(
            native_pixel_size(Some(larger_text), macbook_pro_14_modes),
            Some((3024, 1964))
        );
        // No current mode at all, but the list still knows the panel.
        assert_eq!(
            native_pixel_size(None, macbook_pro_14_modes),
            Some((3024, 1964))
        );
    }

    #[test]
    fn without_a_native_mode_the_current_mode_is_reported() {
        let unflagged = || vec![mode(1920, 1080, SCALED), mode(3840, 2160, SCALED)];
        assert_eq!(
            native_pixel_size(Some(mode(3840, 2160, SCALED)), unflagged),
            Some((3840, 2160))
        );
        assert_eq!(
            native_pixel_size(Some(mode(1920, 1080, SCALED)), Vec::new),
            Some((1920, 1080))
        );
        assert_eq!(native_pixel_size(None, unflagged), None);
        assert_eq!(native_pixel_size(None, Vec::new), None);
    }
}

/// Keyboard backlight: reverse-map PWM duty cycle through the nits-to-pwm table
/// to recover the actual 0-100% brightness level. Caches the normalized PWM
/// calibration curve (`0.0..=1.0` fractions of `total_period`) so the `CFData`
/// table is decoded only once instead of every tick.
#[derive(Default)]
struct KeyboardBrightnessReader {
    normalized_pwm_curve: Option<Vec<f32>>,
}

impl KeyboardBrightnessReader {
    fn read(&mut self) -> Option<f32> {
        // SAFETY: `IOServiceGetMatchingServices` consumes `matching`; the
        // iterator is released after the loop and each service once, on
        // every path through the body. `IORegistryEntryGetName` writes an
        // `io_name_t` (128 bytes, NUL included) into a buffer of that size.
        // The properties dictionary is owned here, read (type-checked by
        // `cf_utils` and `read_pwm_table`) while alive, and released once.
        unsafe {
            let matching = IOServiceMatching(b"AppleARMPWMDevice\0".as_ptr() as *const i8);
            if matching.is_null() {
                return None;
            }

            let mut iter: u32 = 0;
            if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
                return None;
            }

            let mut result: Option<f32> = None;

            loop {
                let service = IOIteratorNext(iter);
                if service == 0 {
                    break;
                }

                let mut name_buf = [0i8; 128];
                name_buf[127] = 0;
                if IORegistryEntryGetName(service, name_buf.as_mut_ptr()) != 0 {
                    IOObjectRelease(service);
                    continue;
                }
                let name = std::ffi::CStr::from_ptr(name_buf.as_ptr()).to_string_lossy();

                if name.contains("kbd-backlight") {
                    let mut props: CFMutableDictionaryRef = std::ptr::null_mut();
                    if IORegistryEntryCreateCFProperties(service, &mut props, std::ptr::null(), 0)
                        == 0
                        && !props.is_null()
                    {
                        let dict = props as CFDictionaryRef;
                        let high =
                            cf_utils::cfdict_get_i64(dict, "high-period").unwrap_or(0) as f64;
                        let low = cf_utils::cfdict_get_i64(dict, "low-period").unwrap_or(0) as f64;
                        let total = high + low;

                        if total > 0.0 {
                            let curve = self
                                .normalized_pwm_curve
                                .get_or_insert_with(|| read_pwm_table(dict, 1.0));
                            if !curve.is_empty() {
                                let duty = (high / total) as f32;
                                result = Some(reverse_lookup_brightness(curve, duty));
                            } else {
                                result = Some((high / total) as f32);
                            }
                        }
                        cf_utils::cf_release(props as _);
                    }
                }

                IOObjectRelease(service);
                if result.is_some() {
                    break;
                }
            }

            IOObjectRelease(iter);
            result
        }
    }
}

/// Read nits-to-pwm-percentage-part1 table, scale entries to high-period space.
/// Part1 covers the keyboard's usable brightness range.
///
/// # Safety
/// `dict` must be null or point to a live CoreFoundation object.
unsafe fn read_pwm_table(dict: CFDictionaryRef, total_period: f64) -> Vec<f32> {
    use core_foundation_sys::data::{CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID};

    // Use part1 as the primary lookup table — it covers the normal brightness range.
    // Part2 extends to higher nits (different driver mode) and isn't used here.
    // SAFETY: `cfdict_get` accepts any live object (the caller's contract).
    // The value is borrowed from `dict` and is treated as a `CFData` only
    // once its type says so: the registry is free to hold anything under
    // this key. A `CFData`'s byte pointer is valid for its length while the
    // dictionary is alive, and the bytes are copied out before returning.
    let raw: Vec<u32> = unsafe {
        let val = cf_utils::cfdict_get(dict, "nits-to-pwm-percentage-part1");
        if val.is_null() || core_foundation_sys::base::CFGetTypeID(val) != CFDataGetTypeID() {
            return Vec::new();
        }
        let len = CFDataGetLength(val as _);
        let ptr = CFDataGetBytePtr(val as _);
        if ptr.is_null() || len < 4 {
            return Vec::new();
        }
        std::slice::from_raw_parts(ptr, len as usize)
            .chunks(4)
            .filter(|c| c.len() == 4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    };

    let max_raw = raw.iter().copied().max().unwrap_or(0);
    if max_raw == 0 {
        return Vec::new();
    }

    // Scale: last entry in part1 = max high-period for keyboard brightness
    let scale = total_period as f32 / max_raw as f32;
    raw.iter().map(|&v| v as f32 * scale).collect()
}

/// Given a sorted table of high-period values (one per brightness step),
/// find where `current_hp` falls and return 0.0–1.0 brightness.
fn reverse_lookup_brightness(table: &[f32], current_hp: f32) -> f32 {
    if table.is_empty() {
        return 0.0;
    }
    if current_hp <= table[0] {
        return 0.0;
    }
    if current_hp >= *table.last().unwrap() {
        return 1.0;
    }
    // Binary search for the insertion point, then interpolate
    let pos = table.partition_point(|&v| v < current_hp);
    if pos == 0 {
        return 0.0;
    }
    let lo = table[pos - 1];
    let hi = table[pos];
    let frac = if hi > lo {
        (current_hp - lo) / (hi - lo)
    } else {
        0.0
    };
    let idx = (pos - 1) as f32 + frac;
    (idx / (table.len() - 1) as f32).clamp(0.0, 1.0)
}

// ── Audio: volume via CoreAudio + playback detection via power assertions ────

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyData(
        object_id: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const libc::c_void,
        data_size: *mut u32,
        data: *mut libc::c_void,
    ) -> i32;
}

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

const AUDIO_OBJECT_SYSTEM: u32 = 1;
const AUDIO_HARDWARE_PROP_DEFAULT_OUTPUT: u32 = u32::from_be_bytes(*b"dOut");
const AUDIO_DEVICE_PROP_VOLUME_SCALAR: u32 = u32::from_be_bytes(*b"volm");
const AUDIO_DEVICE_PROP_MUTE: u32 = u32::from_be_bytes(*b"mute");
const AUDIO_OBJECT_PROP_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
const AUDIO_OBJECT_PROP_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const AUDIO_OBJECT_PROP_ELEMENT_MAIN: u32 = 0;

pub fn read_audio_volume() -> (Option<f32>, bool) {
    // SAFETY: each `AudioObjectGetPropertyData` call gets a valid property
    // address, no qualifier, and a buffer whose size is passed with it:
    // `AudioDeviceID` and the mute flag are `UInt32`, the volume scalar is
    // `Float32`. The call writes at most the size it is given.
    unsafe {
        let addr = AudioObjectPropertyAddress {
            selector: AUDIO_HARDWARE_PROP_DEFAULT_OUTPUT,
            scope: AUDIO_OBJECT_PROP_SCOPE_GLOBAL,
            element: AUDIO_OBJECT_PROP_ELEMENT_MAIN,
        };
        let mut device_id: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let kr = AudioObjectGetPropertyData(
            AUDIO_OBJECT_SYSTEM,
            &addr,
            0,
            std::ptr::null(),
            &mut size,
            &mut device_id as *mut u32 as *mut libc::c_void,
        );
        if kr != 0 || device_id == 0 {
            return (None, false);
        }

        let vol_addr = AudioObjectPropertyAddress {
            selector: AUDIO_DEVICE_PROP_VOLUME_SCALAR,
            scope: AUDIO_OBJECT_PROP_SCOPE_OUTPUT,
            element: AUDIO_OBJECT_PROP_ELEMENT_MAIN,
        };
        let mut volume: f32 = 0.0;
        let mut vol_size = std::mem::size_of::<f32>() as u32;
        let vol_ok = AudioObjectGetPropertyData(
            device_id,
            &vol_addr,
            0,
            std::ptr::null(),
            &mut vol_size,
            &mut volume as *mut f32 as *mut libc::c_void,
        ) == 0;

        let mute_addr = AudioObjectPropertyAddress {
            selector: AUDIO_DEVICE_PROP_MUTE,
            scope: AUDIO_OBJECT_PROP_SCOPE_OUTPUT,
            element: AUDIO_OBJECT_PROP_ELEMENT_MAIN,
        };
        let mut muted: u32 = 0;
        let mut mute_size = std::mem::size_of::<u32>() as u32;
        let _ = AudioObjectGetPropertyData(
            device_id,
            &mute_addr,
            0,
            std::ptr::null(),
            &mut mute_size,
            &mut muted as *mut u32 as *mut libc::c_void,
        );

        let vol_pct = if vol_ok {
            Some((volume * 100.0).clamp(0.0, 100.0))
        } else {
            None
        };
        (vol_pct, muted != 0)
    }
}

fn detect_audio_from_assertions(assertions: &[crate::types::PowerAssertion]) -> (bool, bool) {
    let device_active = assertions
        .iter()
        .any(|a| a.name.contains("BuiltInSpeakerDevice") || a.name.contains("audio-out"));
    let playing = assertions
        .iter()
        .any(|a| peripherals::is_playback_assertion_name(&a.name));
    (device_active, playing)
}

fn build_audio_info(device_active: bool, playing: bool) -> AudioInfo {
    let (volume, muted) = read_audio_volume();

    let effective_vol = if muted {
        0.0
    } else {
        volume.unwrap_or(0.0) / 100.0
    };
    let estimated_power_w = match (device_active, playing) {
        (false, _) => 0.0,
        (true, true) => AUDIO_IDLE_W + effective_vol * effective_vol * MAX_SPEAKER_W,
        (true, false) => AUDIO_IDLE_W,
    };

    AudioInfo {
        volume_pct: volume,
        muted,
        device_active,
        playing,
        estimated_power_w,
    }
}

// ── GPU core count from IORegistry ───────────────────────────────────────────

/// GPU core count: the `gpu-core-count` property of the AGX accelerator, the
/// registry service that `read_gpu_utilization` polls. 0 when there is none.
fn read_gpu_core_count() -> u32 {
    // SAFETY: IOKit calls on objects owned by this function. The matching
    // dictionary is consumed by IOServiceGetMatchingServices; the iterator,
    // every service it yields and every property dictionary are released
    // exactly once, and `props` is alive while `gpu_core_count_prop` reads it.
    unsafe {
        // Every AGXAcceleratorG<generation><variant> driver class derives from
        // IOAccelerator, so the base class finds the GPU on any chip.
        let matching = IOServiceMatching(b"IOAccelerator\0".as_ptr() as *const i8);
        if matching.is_null() {
            return 0;
        }
        let mut iter: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
            return 0;
        }
        let mut cores = None;
        while cores.is_none() {
            let service = IOIteratorNext(iter);
            if service == 0 {
                break;
            }
            let mut props = std::ptr::null_mut();
            if IORegistryEntryCreateCFProperties(service, &mut props, std::ptr::null(), 0) == 0
                && !props.is_null()
            {
                cores = gpu_core_count_prop(props as CFDictionaryRef);
                cf_utils::cf_release(props as _);
            }
            IOObjectRelease(service);
        }
        IOObjectRelease(iter);
        cores.unwrap_or(0)
    }
}

/// `gpu-core-count` from the properties of one accelerator service. The value
/// is whatever the driver published; `cfdict_get_i64` reads anything but a
/// CFNumber as missing.
///
/// # Safety
/// `props` must be null or point to a live CoreFoundation object.
unsafe fn gpu_core_count_prop(props: CFDictionaryRef) -> Option<u32> {
    cf_utils::cfdict_get_i64(props, "gpu-core-count").and_then(|n| u32::try_from(n).ok())
}

#[cfg(test)]
mod gpu_core_count_tests {
    use super::gpu_core_count_prop;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;

    fn prop_of(pairs: &[(&str, CFType)]) -> Option<u32> {
        let pairs: Vec<(CFString, CFType)> = pairs
            .iter()
            .map(|(key, value)| (CFString::new(key), value.clone()))
            .collect();
        let dict = CFDictionary::from_CFType_pairs(&pairs);
        // SAFETY: `dict` is a valid CFDictionary that outlives the call.
        unsafe { gpu_core_count_prop(dict.as_concrete_TypeRef()) }
    }

    #[test]
    fn reads_a_number_property() {
        let cores = CFNumber::from(40i64).as_CFType();
        let other = CFNumber::from(7i64).as_CFType();
        assert_eq!(
            prop_of(&[("gpu-core-count", cores), ("other", other)]),
            Some(40)
        );
    }

    #[test]
    fn ignores_a_missing_non_number_or_negative_property() {
        let other = CFNumber::from(7i64).as_CFType();
        assert_eq!(prop_of(&[("other", other)]), None);
        let text = CFString::new("40").as_CFType();
        assert_eq!(prop_of(&[("gpu-core-count", text)]), None);
        let negative = CFNumber::from(-1i64).as_CFType();
        assert_eq!(prop_of(&[("gpu-core-count", negative)]), None);
    }
}

// ── Sampler ──────────────────────────────────────────────────────────────────

// ── Per-process energy via proc_pid_rusage ───────────────────────────────────

// The reader and the accounting live in `process_power`. Re-exported so that
// `metrics::read_all_process_energy` keeps working for existing callers.
pub use crate::process_power::read_all_process_energy;

fn read_dram_gb() -> u32 {
    crate::topology::sysctl_u64("hw.memsize")
        .map(|bytes| (bytes / (1024 * 1024 * 1024)) as u32)
        .unwrap_or(0)
}

fn read_ssd_model() -> String {
    // SAFETY: `IOServiceGetMatchingServices` consumes `matching`; the
    // iterator and the entry from it are each released once on every path.
    // The properties dictionary is owned here; the two strings are copied
    // out of it (type-checked by `cf_utils`) before it is released.
    unsafe {
        let matching = IOServiceMatching(b"IONVMeController\0".as_ptr() as *const i8);
        if matching.is_null() {
            return String::new();
        }
        let mut iter: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
            return String::new();
        }
        let entry = IOIteratorNext(iter);
        if entry == 0 {
            IOObjectRelease(iter);
            return String::new();
        }
        let mut props = std::ptr::null_mut();
        let mut model = String::new();
        let mut interconnect = String::new();
        if IORegistryEntryCreateCFProperties(entry, &mut props, std::ptr::null(), 0) == 0
            && !props.is_null()
        {
            let dict = props as core_foundation_sys::dictionary::CFDictionaryRef;
            model = cf_utils::cfdict_get_string(dict, "Model Number")
                .unwrap_or_default()
                .trim()
                .to_string();
            interconnect =
                cf_utils::cfdict_get_string(dict, "Physical Interconnect").unwrap_or_default();
            cf_utils::cf_release(props as _);
        }
        IOObjectRelease(entry);
        IOObjectRelease(iter);
        if !model.is_empty() {
            format!("{}, {}", model, interconnect)
        } else {
            "NVMe".into()
        }
    }
}

extern "C" {
    fn host_statistics64(host: u32, flavor: i32, info: *mut u8, count: *mut u32) -> i32;
    fn host_page_size(host: u32, out_page_size: *mut usize) -> i32;
}
const HOST_VM_INFO64: i32 = 4;
const HOST_VM_INFO64_COUNT: u32 = 38; // HOST_VM_INFO64_REV1_COUNT: VmStats64 in integer_t units

/// `vm_statistics64` from <mach/vm_statistics.h> up to its revision 1, which
/// is all the kernel fills in for HOST_VM_INFO64_COUNT. The `*_count` fields
/// are numbers of pages.
#[repr(C)]
#[derive(Default)]
struct VmStats64 {
    free_count: u32,
    active_count: u32,
    inactive_count: u32,
    wire_count: u32,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: u32,
    throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    total_uncompressed_pages_in_compressor: u64,
}

// host_statistics64 writes HOST_VM_INFO64_COUNT integers into a VmStats64.
const _: () = assert!(
    std::mem::size_of::<VmStats64>() == HOST_VM_INFO64_COUNT as usize * std::mem::size_of::<i32>()
);

/// Pages behind Activity Monitor's "Memory Used": app memory (anonymous pages
/// that are not purgeable) + wired + compressor. File cache and purgeable
/// pages are left out because the kernel gives them up on demand; counting
/// them (active + inactive) made the figure creep up to the whole RAM on any
/// Mac with some uptime.
fn mem_used_pages(vm: &VmStats64) -> u64 {
    let app = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64);
    app + vm.wire_count as u64 + vm.compressor_page_count as u64
}

fn read_vm_snapshot() -> Option<(f32, u64, u64)> {
    let mut vm = VmStats64::default();
    let mut count = HOST_VM_INFO64_COUNT;
    let mut page_size: usize = 0;
    // SAFETY: `vm` is `count` integers long (asserted at compile time above),
    // and the kernel writes at most `count` of them; `page_size` is a valid
    // `vm_size_t` to write to.
    let ok = unsafe {
        let host = mach_host_self();
        host_statistics64(
            host,
            HOST_VM_INFO64,
            &mut vm as *mut VmStats64 as *mut u8,
            &mut count,
        ) == 0
            && host_page_size(host, &mut page_size) == 0
    };
    if !ok {
        return None;
    }
    let ps = page_size as u64;
    let used_gb = (mem_used_pages(&vm) * ps) as f32 / (1024.0 * 1024.0 * 1024.0);
    Some((
        used_gb,
        vm.swapins.saturating_mul(ps),
        vm.swapouts.saturating_mul(ps),
    ))
}

pub fn read_mem_used_gb() -> f32 {
    read_vm_snapshot().map(|(gb, _, _)| gb).unwrap_or(0.0)
}

extern "C" {
    fn notify_register_check(name: *const libc::c_char, out_token: *mut libc::c_int) -> u32;
    fn notify_get_state(token: libc::c_int, state64: *mut u64) -> u32;
}

/// Reads system thermal pressure in ~5 ns via Darwin shared-memory notify token.
pub fn read_thermal_pressure() -> ThermalPressure {
    static TOKEN: std::sync::OnceLock<Option<libc::c_int>> = std::sync::OnceLock::new();
    let Some(token) = *TOKEN.get_or_init(|| {
        let mut tok: libc::c_int = 0;
        // SAFETY: the name is NUL-terminated and `tok` is a valid `int` for
        // the token. The token is never cancelled: it is kept for the life
        // of the process.
        let status = unsafe {
            notify_register_check(c"com.apple.system.thermalpressurelevel".as_ptr(), &mut tok)
        };
        (status == 0).then_some(tok)
    }) else {
        return ThermalPressure::Nominal;
    };
    let mut state: u64 = 0;
    // SAFETY: `token` came from a successful registration and is still
    // registered; `state` is a valid `uint64_t` to write to.
    if unsafe { notify_get_state(token, &mut state) } != 0 {
        return ThermalPressure::Nominal;
    }
    match state {
        0 => ThermalPressure::Nominal,
        1 => ThermalPressure::Fair,
        2 => ThermalPressure::Serious,
        _ => ThermalPressure::Critical,
    }
}

pub fn read_mem_pressure() -> MemPressure {
    match crate::topology::sysctl_u32("kern.memorystatus_vm_pressure_level").unwrap_or(1) {
        2 => MemPressure::Warn,
        4 => MemPressure::Critical,
        _ => MemPressure::Normal,
    }
}

/// (device, renderer, tiler) utilisation in percent as the GPU driver reports
/// them; all zero when there is no such driver (virtual machines).
pub fn read_gpu_utilization() -> (u32, u32, u32) {
    // Every Apple GPU driver (AGXAcceleratorG13G ... AGXAcceleratorG17X) is a
    // subclass of IOAccelerator, so matching the base class also finds the
    // generations that do not exist yet.
    // SAFETY: the class name is NUL-terminated, the only thing
    // try_gpu_util_class requires of its argument.
    unsafe { try_gpu_util_class(b"IOAccelerator\0") }
}

/// The utilisation figures of the first service of the IOKit class
/// `class_name`; zeros if there is none or it publishes none.
///
/// # Safety
/// `class_name` must end with a NUL byte: it is passed to IOKit as a C
/// string. (Inside, `IOServiceGetMatchingService` consumes the matching
/// dictionary, the service is released once, and the property, owned under
/// the Create rule, is released once after the last read from it.)
unsafe fn try_gpu_util_class(class_name: &[u8]) -> (u32, u32, u32) {
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;

    let matching = IOServiceMatching(class_name.as_ptr() as *const i8);
    if matching.is_null() {
        return (0, 0, 0);
    }
    let service = IOServiceGetMatchingService(0, matching);
    if service == 0 {
        return (0, 0, 0);
    }
    // Only this one property. Copying the driver's whole table (37 keys on an
    // M5 Max) for three numbers took 775 µs per reading; this takes 17 µs
    // and returns the same dictionary.
    let key = CFString::new("PerformanceStatistics");
    let stats =
        IORegistryEntryCreateCFProperty(service, key.as_concrete_TypeRef(), std::ptr::null(), 0);
    IOObjectRelease(service);
    // Any IOAccelerator can match, so do not take it on trust that the
    // property is the dictionary the Apple GPU drivers publish: `cfdict_get_i64`
    // reads a missing property (null) or one of any other type as "no value".
    let dict = stats as CFDictionaryRef;
    let percent = |key| cf_utils::cfdict_get_i64(dict, key).unwrap_or(0) as u32;
    let result = (
        percent("Device Utilization %"),
        percent("Renderer Utilization %"),
        percent("Tiler Utilization %"),
    );
    cf_utils::cf_release(stats);
    result
}

/// IOReport GPU residency (percent) from which all zeros from the driver
/// cannot be a GPU that had nothing to do.
const GPU_BUSY_MIN_PCT: u32 = 5;
/// Collided readings in a row that keep the last good values. After that the
/// values would be too old to pass for a measurement and the zeros go out.
const GPU_MAX_BRIDGED_READS: u32 = 5;

/// Tells driver readings that lost a race from real ones.
///
/// The GPU driver refreshes its utilisation figures only every 130-270 ms
/// (measured on an M5 Max) and a read clears them until the next refresh.
/// Whoever reads second in between gets 0/0/0: another macpow, Activity
/// Monitor, ioreg, or this process itself at a short sampling interval.
/// IOReport's GPU residency is not affected, so all zeros while IOReport
/// shows a busy GPU mean "no data", not "idle". Reading again would not
/// help: it takes the next refresh away from the other reader.
#[derive(Default)]
struct GpuCollisionFilter {
    bridged_reads: u32,
}

impl GpuCollisionFilter {
    /// The (renderer, tiler) pair to publish for a driver reading, or `None`
    /// when the reading collided and the last published pair should stay.
    fn accept(
        &mut self,
        (device, renderer, tiler): (u32, u32, u32),
        ioreport_device_pct: u32,
    ) -> Option<(u32, u32)> {
        let collided =
            (device, renderer, tiler) == (0, 0, 0) && ioreport_device_pct >= GPU_BUSY_MIN_PCT;
        if !collided {
            self.bridged_reads = 0;
        } else if self.bridged_reads < GPU_MAX_BRIDGED_READS {
            self.bridged_reads += 1;
            return None;
        }
        Some((renderer, tiler))
    }
}

// ── System stats: CPU usage, memory, GPU utilisation ─────────────────────────

/// One reading of the metrics that come from Mach and the IORegistry alone.
/// They need neither the SMC nor IOReport, so they also work in a virtual
/// machine or a sandbox where those are missing.
struct SystemStats {
    cpu_usage_pct: Vec<f32>,
    mem_used_gb: f32,
    swap_in_bps: f64,
    swap_out_bps: f64,
    mem_pressure: MemPressure,
    thermal_pressure: ThermalPressure,
    /// (device, renderer, tiler) as the GPU driver reported them.
    gpu_util: (u32, u32, u32),
}

#[derive(Default)]
struct SystemStatsReader {
    prev_cpu_ticks: Vec<(u64, u64)>,
    prev_swap: Option<(u64, u64, Instant)>,
}

impl SystemStatsReader {
    fn read(&mut self) -> SystemStats {
        let cpu_ticks = read_cpu_ticks();
        let cpu_usage_pct = compute_cpu_usage(&self.prev_cpu_ticks, &cpu_ticks);
        self.prev_cpu_ticks = cpu_ticks;

        let now = Instant::now();
        let (mem_used_gb, swap_in_bps, swap_out_bps) = match read_vm_snapshot() {
            Some((gb, si, so)) => {
                let rates = match self.prev_swap {
                    Some((psi, pso, pt)) => {
                        let dt_s = now.duration_since(pt).as_secs_f64();
                        if dt_s > 0.005 {
                            (
                                si.saturating_sub(psi) as f64 / dt_s,
                                so.saturating_sub(pso) as f64 / dt_s,
                            )
                        } else {
                            (0.0, 0.0)
                        }
                    }
                    None => (0.0, 0.0),
                };
                self.prev_swap = Some((si, so, now));
                (gb, rates.0, rates.1)
            }
            None => (0.0, 0.0, 0.0),
        };

        SystemStats {
            cpu_usage_pct,
            mem_used_gb,
            swap_in_bps,
            swap_out_bps,
            mem_pressure: read_mem_pressure(),
            thermal_pressure: read_thermal_pressure(),
            gpu_util: read_gpu_utilization(),
        }
    }
}

// ── Per-CPU utilization via Mach host_processor_info ─────────────────────────

extern "C" {
    fn host_processor_info(
        host: u32,
        flavor: i32,
        out_cpu_count: *mut u32,
        out_info: *mut *mut i32,
        out_count: *mut u32,
    ) -> i32;
    fn mach_host_self() -> u32;
    fn vm_deallocate(target: u32, address: usize, size: usize) -> i32;
}

const PROCESSOR_CPU_LOAD_INFO: i32 = 2;
const CPU_STATE_USER: usize = 0;
const CPU_STATE_SYSTEM: usize = 1;
const CPU_STATE_IDLE: usize = 2;
const CPU_STATE_NICE: usize = 3;
const CPU_LOAD_FIELDS: usize = 4;

/// `(used, total)` ticks of each logical CPU since boot.
///
/// The kernel's counters are 32-bit (`natural_t`) and are widened without a
/// sign: read as `i32` they turned into numbers near 2^64 once a counter
/// passed 2^31, which the idle one does after 248 days of uptime.
pub fn read_cpu_ticks() -> Vec<(u64, u64)> {
    let mut ncpu: u32 = 0;
    let mut info: *mut i32 = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: the three out-pointers are valid for the call. On success the
    // kernel maps an array of `count` integers into this task and stores its
    // address in `info`.
    let kr = unsafe {
        host_processor_info(
            mach_host_self(),
            PROCESSOR_CPU_LOAD_INFO,
            &mut ncpu,
            &mut info,
            &mut count,
        )
    };
    if kr != 0 || info.is_null() {
        return Vec::new();
    }
    // SAFETY: `info` points to `count` integers (see above), which stay
    // mapped until the `vm_deallocate` below; the slice is not used after it.
    // The array is ours to unmap: it is passed its own address and its size
    // in bytes, once, on the only way out from here.
    unsafe {
        let result = cpu_ticks_from_load_info(
            std::slice::from_raw_parts(info, count as usize),
            ncpu as usize,
        );
        vm_deallocate(
            crate::iokit_ffi::mach_task_self(),
            info as usize,
            count as usize * std::mem::size_of::<i32>(),
        );
        result
    }
}

/// `(used, total)` per CPU from a `PROCESSOR_CPU_LOAD_INFO` array: four
/// counters per CPU, for at most `ncpu` CPUs and never past the end of
/// `info`, whatever `ncpu` claims.
fn cpu_ticks_from_load_info(info: &[i32], ncpu: usize) -> Vec<(u64, u64)> {
    info.as_chunks::<CPU_LOAD_FIELDS>()
        .0
        .iter()
        .take(ncpu)
        .map(|cpu| {
            // The counters are unsigned in the kernel; the array is only
            // declared as `integer_t`.
            let state = |i: usize| u64::from(cpu[i] as u32);
            let used = state(CPU_STATE_USER) + state(CPU_STATE_SYSTEM);
            let total = used + state(CPU_STATE_IDLE) + state(CPU_STATE_NICE);
            (used, total)
        })
        .collect()
}

fn compute_cpu_usage(prev: &[(u64, u64)], cur: &[(u64, u64)]) -> Vec<f32> {
    cur.iter()
        .zip(prev.iter())
        .map(|((cu, ct), (pu, pt))| {
            let dt = ct.saturating_sub(*pt);
            let du = cu.saturating_sub(*pu);
            if dt > 0 {
                (du as f32 / dt as f32 * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        })
        .collect()
}

use std::sync::{Arc, Condvar, Mutex};

/// Cooperative shutdown signal that wakes sleeping sampler threads immediately
/// on `Drop` instead of blocking up to a full sampling period (or 10 s for
/// Bluetooth).
#[derive(Default)]
struct StopSignal {
    stopped: Mutex<bool>,
    cvar: Condvar,
}

impl StopSignal {
    fn is_running(&self) -> bool {
        !*self.stopped.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `timeout`, returning `true` if the sampler is still running
    /// and `false` immediately once `stop()` is called.
    fn wait(&self, timeout: Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return false;
        }
        let (guard, _) = self
            .cvar
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
        !*guard
    }

    fn stop(&self) {
        let mut guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        self.cvar.notify_all();
    }
}

/// Assign `PowerOutDetails` entries to USB devices without duplicates.
/// Returns one `Option<f32>` per device (matched only by exact `location_id` or
/// by controller ID) plus the indices of sourcing ports that matched no
/// enumerated device (charging-only devices, issue #15).
pub fn assign_usb_port_power(
    ports: &[UsbPortPower],
    devices: &[UsbDevice],
) -> (Vec<Option<f32>>, Vec<usize>) {
    let mut result = vec![None; devices.len()];
    if ports.is_empty() {
        return (result, Vec::new());
    }
    let mut claimed = vec![false; ports.len()];

    // Pass 1: exact location_id match
    for (di, dev) in devices.iter().enumerate() {
        if dev.location_id == 0 {
            continue;
        }
        for (pi, port) in ports.iter().enumerate() {
            if !claimed[pi] && port.location_id != 0 && port.location_id == dev.location_id {
                if port.power_w > 0.0 {
                    result[di] = Some(port.power_w);
                }
                claimed[pi] = true;
                break;
            }
        }
    }

    // Pass 2: match by (controller_id + 1) where controller_id = location_id >> 24.
    // On Apple Silicon Macs, USB controller IDs are 0-indexed while PowerOutDetails
    // PortIndex is 1-indexed, so port_index = controller_id + 1.
    for (di, dev) in devices.iter().enumerate() {
        if result[di].is_some() || dev.location_id == 0 {
            continue;
        }
        let controller_id = (dev.location_id >> 24) & 0xFF;
        let expected_port = controller_id + 1;
        for (pi, port) in ports.iter().enumerate() {
            if !claimed[pi] && port.port_index == expected_port {
                if port.power_w > 0.0 {
                    result[di] = Some(port.power_w);
                }
                claimed[pi] = true;
                break;
            }
        }
    }

    let orphans: Vec<usize> = (0..ports.len())
        .filter(|pi| !claimed[*pi] && ports[*pi].sourcing)
        .collect();

    (result, orphans)
}

/// The shortest sampling period, in milliseconds. The sources do not change
/// faster, and a shorter period only makes every source thread spin. The CLI
/// builds its `--interval` range from this, so the two cannot disagree.
pub const MIN_INTERVAL_MS: u64 = 100;

/// The period every source thread sleeps between reads: `interval_ms`, raised
/// to `MIN_INTERVAL_MS`.
fn sampling_period(interval_ms: u64) -> Duration {
    Duration::from_millis(interval_ms.max(MIN_INTERVAL_MS))
}

/// The longest time between two reads of the interface byte counters.
///
/// `getifaddrs` reports them as 32-bit numbers, which start over every
/// 4 GiB. The difference of two reads is right as long as less than 4 GiB
/// moved between them; beyond that, whole multiples of 4 GiB are missing
/// from the totals and the rates. Read once per `--interval 60000` that
/// takes a sustained 573 Mbit/s. Read twice a second it takes 69 Gbit/s
/// (the fastest Ethernet a Mac ships with is 10 Gbit/s).
const NET_COUNTERS_POLL: Duration = Duration::from_millis(500);

/// How often the interface counters are read for a sampling period of `dt`:
/// once per period, but at least every [`NET_COUNTERS_POLL`].
fn net_counters_poll_period(dt: Duration) -> Duration {
    dt.min(NET_COUNTERS_POLL)
}

/// Bytes in and out, added up over the reads of one sampling interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NetBytes {
    bytes_in: u64,
    bytes_out: u64,
}

impl NetBytes {
    fn add(&mut self, (bytes_in, bytes_out): (u64, u64)) {
        self.bytes_in += bytes_in;
        self.bytes_out += bytes_out;
    }

    /// The average rates over the `dt_s` seconds the bytes were gathered in.
    fn rates(&self, dt_s: f64) -> NetworkInfo {
        if dt_s <= 0.0 {
            return NetworkInfo::default();
        }
        NetworkInfo {
            bytes_in_per_sec: self.bytes_in as f64 / dt_s,
            bytes_out_per_sec: self.bytes_out as f64 / dt_s,
        }
    }
}

/// What the interface counters moved by since the last publication: all
/// interfaces, and the Ethernet and Wi-Fi ones on their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NetByteWindow {
    all: NetBytes,
    eth: NetBytes,
    wifi: NetBytes,
}

impl NetByteWindow {
    /// Adds what the counters moved by between two consecutive reads.
    /// `eth_iface` and `wifi_iface` name the two interfaces (empty: none).
    fn add(
        &mut self,
        prev: &io_counters::NetCounters,
        cur: &io_counters::NetCounters,
        eth_iface: &str,
        wifi_iface: &str,
    ) {
        self.all.add(io_counters::compute_net_deltas(prev, cur));
        if !eth_iface.is_empty() {
            self.eth
                .add(io_counters::compute_net_deltas_iface(prev, cur, eth_iface));
        }
        if !wifi_iface.is_empty() {
            self.wifi
                .add(io_counters::compute_net_deltas_iface(prev, cur, wifi_iface));
        }
    }
}

#[derive(Clone, Default)]
struct StaticSnapshot {
    gpu_cores: u32,
    dram_gb: u32,
    ssd_model: String,
    cpu_tier_names: Vec<String>,
    cpu_high_tier: Vec<bool>,
}

fn spawn_periodic(
    handles: &mut Vec<std::thread::JoinHandle<()>>,
    stop: &Arc<StopSignal>,
    period: Duration,
    mut tick: impl FnMut() + Send + 'static,
) {
    let stop = stop.clone();
    handles.push(std::thread::spawn(move || {
        while stop.is_running() {
            tick();
            if !stop.wait(period) {
                break;
            }
        }
    }));
}

/// Readings a [`Sampler`] can leave out when its front end has no use for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SamplerOptions {
    /// Read the temperature sensors that belong to no known category
    /// ([`crate::smc::TEMP_CATEGORY_OTHER`]). On by default, so that
    /// `Metrics::temperatures` lists every sensor. They are 147 of the 351
    /// sensors of an M5 Max and each costs a system call per sample. A front
    /// end that shows temperatures by category only, like macpow's TUI,
    /// turns them off: the SMC thread then used 31 % less CPU time there.
    pub uncategorized_temps: bool,
    /// Fall back to `/usr/sbin/ipconfig getsummary` to resolve the Wi-Fi SSID
    /// when CoreWLAN withholds it. On by default for `--json`; off in the TUI,
    /// which does not display the SSID.
    pub wifi_ssid: bool,
    /// Populate the full `Metrics::power_assertions` vector on every tick. On
    /// by default for `--json`; off in the TUI, which only needs the two audio
    /// playback booleans.
    pub full_power_assertions: bool,
    /// Break each process's network traffic down by remote host
    /// (`ProcessPower::net_endpoints`). On by default, like every reading.
    ///
    /// Naming the hosts is the one thing a sampler does that leaves the
    /// machine: reverse DNS lookups for the public addresses processes are
    /// connected to and forward lookups for host names on their command
    /// lines, both through the system resolver. It also costs a scan of the
    /// sockets of every active process per sample. `--json` turns it off: the
    /// breakdown is not part of its output, so the lookups would be made for
    /// nothing. Per-process byte totals do not depend on it.
    pub process_net_endpoints: bool,
    /// Name the remote hosts of `process_net_endpoints` with the help of DNS.
    /// On by default. Off, no lookup is sent: hosts are named from
    /// `/etc/hosts`, `~/.ssh/config` and the built-in table of well-known
    /// address ranges, and shown by address otherwise
    /// ([`crate::io_counters::DnsResolver::offline`]). Without
    /// `process_net_endpoints` there is nothing to name, and this option
    /// changes nothing.
    pub dns_lookups: bool,
    /// Read the temperature sensors at all (`Metrics::temperatures`). On by
    /// default. Finding them walks the whole SMC key table once at start;
    /// a front end that shows no temperatures saves that.
    pub temperatures: bool,
    /// Read the network byte counters of each process (`net_rx_bytes`,
    /// `net_tx_bytes` and what is derived from them). On by default. They
    /// come from `nettop`, a subprocess started every two seconds. Without
    /// them there is nothing for `process_net_endpoints` to break down.
    pub process_net_counters: bool,
    /// Read which processes own windows, and the window titles
    /// (`ProcessPower::window_title` and its neighbours). On by default.
    pub process_windows: bool,
    /// Read what is around the SoC: battery and adapter, display, keyboard
    /// backlight, audio, the network interfaces, USB, Bluetooth, Wi-Fi and
    /// Ethernet. On by default. Off, none of their threads is started and
    /// their fields keep their default values; what remains is the SoC
    /// (IOReport), the SMC, system statistics, the disk and the processes.
    pub peripherals: bool,
}

impl Default for SamplerOptions {
    fn default() -> Self {
        Self {
            uncategorized_temps: true,
            wifi_ssid: true,
            full_power_assertions: true,
            process_net_endpoints: true,
            dns_lookups: true,
            temperatures: true,
            process_net_counters: true,
            process_windows: true,
            peripherals: true,
        }
    }
}

pub struct Sampler {
    shared: Arc<Mutex<Metrics>>,
    static_snapshot: StaticSnapshot,
    stop: Arc<StopSignal>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

impl Sampler {
    /// Starts one thread per source. Each wakes every `interval_ms`, raised to
    /// `MIN_INTERVAL_MS`; the slow sources (Bluetooth batteries, per-process
    /// network counters, the Wi-Fi SSID) refresh at their own cadence.
    pub fn new(interval_ms: u64) -> Self {
        Self::with_options(interval_ms, SamplerOptions::default())
    }

    /// Like [`Sampler::new`], without the readings `options` turns off.
    pub fn with_options(interval_ms: u64, options: SamplerOptions) -> Self {
        // Parallelize init reads — all independent
        let (gpu_cores, dram_gb, ssd_model, max_nits) = std::thread::scope(|s| {
            let h1 = s.spawn(|| std::panic::catch_unwind(read_gpu_core_count).unwrap_or(0));
            let h2 = s.spawn(|| std::panic::catch_unwind(read_dram_gb).unwrap_or(0));
            let h3 = s.spawn(|| std::panic::catch_unwind(read_ssd_model).unwrap_or_default());
            let h4 = s.spawn(|| std::panic::catch_unwind(read_display_max_nits).unwrap_or(500.0));
            (
                h1.join().unwrap_or(0),
                h2.join().unwrap_or(0),
                h3.join().unwrap_or_default(),
                h4.join().unwrap_or(500.0),
            )
        });

        // Pre-seed the active preset so the first display tick has a sane cap
        // for the live-nits formula instead of falling back to panel_max_nits.
        let initial_preset = read_display_preset();
        let mut initial_metrics = Metrics {
            gpu_cores,
            dram_gb,
            ..Default::default()
        };
        if let Some(p) = initial_preset {
            initial_metrics.display.preset_name = p.name;
            initial_metrics.display.preset_max_sdr_nits = p.max_sdr_nits;
            initial_metrics.display.preset_max_hdr_nits = p.max_hdr_nits;
            initial_metrics.display.preset_max_edr_headroom = p.max_edr_headroom;
        }
        let shared = Arc::new(Mutex::new(initial_metrics));
        let topology = crate::topology::CpuTopology::read();
        let static_snapshot = StaticSnapshot {
            gpu_cores,
            dram_gb,
            ssd_model,
            cpu_tier_names: crate::topology::tier_names(&topology).to_vec(),
            cpu_high_tier: topology.high_tier_mask(),
        };
        let stop = Arc::new(StopSignal::default());
        let mut handles = Vec::new();
        let dt = sampling_period(interval_ms);

        // ── IOReport (SoC power + frequencies) ───────────────────────────
        {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let Ok(ior) = IOReportSampler::new() else {
                    // No IOReport at all (any virtual machine, a sandbox):
                    // nothing will ever fill `soc`. Flag it, or its zeros
                    // read as an idle chip.
                    if let Ok(mut mg) = m.lock() {
                        crate::ioreport::mark_unavailable(&mut mg.soc);
                    }
                    return;
                };
                let mut prev = ior.sample().ok();
                let mut estimator = ior.estimator();
                if let Some(ref p) = prev {
                    estimator.seed_core_shares(ior.core_share_prior(p));
                }
                while stop.wait(dt) {
                    if let Ok(cur) = ior.sample() {
                        let backlight = ior.parse_backlight(&cur);
                        if let Some(ref p) = prev {
                            let sample_dt_h = cur.duration_since_secs(p) / 3600.0;
                            if let Ok(raw) = ior.parse_raw(p, &cur) {
                                let mut soc = estimator.assemble(raw);
                                if let Ok(mut mg) = m.lock() {
                                    soc.gpu_util_renderer = mg.soc.gpu_util_renderer;
                                    soc.gpu_util_tiler = mg.soc.gpu_util_tiler;

                                    let c = &mut mg.cumulative;
                                    c.ecpu_wh += soc.ecpu_total_w() as f64 * sample_dt_h;
                                    c.pcpu_wh += soc.pcpu_total_w() as f64 * sample_dt_h;
                                    c.cpu_wh += soc.cpu_w as f64 * sample_dt_h;
                                    // Per-item totals only grow: a sample
                                    // that lists fewer items (no ANE parts
                                    // while the Energy Model is gated) must
                                    // not drop what the others accumulated.
                                    let e_cores = soc
                                        .ecpu_clusters
                                        .iter()
                                        .flat_map(|cl| cl.cores.iter().map(|core| core.watts));
                                    for (i, w) in e_cores.enumerate() {
                                        CumulativeTotals::add_to_slot(
                                            &mut c.ecpu_cores_wh,
                                            i,
                                            w as f64 * sample_dt_h,
                                        );
                                    }
                                    for (i, core) in soc.pcpu_cluster.cores.iter().enumerate() {
                                        CumulativeTotals::add_to_slot(
                                            &mut c.pcpu_cores_wh,
                                            i,
                                            core.watts as f64 * sample_dt_h,
                                        );
                                    }
                                    c.gpu_wh += soc.gpu_w as f64 * sample_dt_h;
                                    c.ane_wh += soc.ane_w as f64 * sample_dt_h;
                                    for (i, (_, w)) in soc.ane_parts.iter().enumerate() {
                                        CumulativeTotals::add_to_slot(
                                            &mut c.ane_parts_wh,
                                            i,
                                            *w as f64 * sample_dt_h,
                                        );
                                    }
                                    c.dram_wh += soc.dram_w as f64 * sample_dt_h;
                                    c.gpu_sram_wh += soc.gpu_sram_w as f64 * sample_dt_h;
                                    c.isp_wh += soc.isp_w as f64 * sample_dt_h;
                                    c.display_soc_wh += soc.display_soc_w as f64 * sample_dt_h;
                                    c.display_ext_wh += soc.display_ext_w as f64 * sample_dt_h;
                                    c.pcie_wh += soc.pcie_w as f64 * sample_dt_h;
                                    c.media_wh += soc.media_w as f64 * sample_dt_h;
                                    c.fabric_wh += soc.fabric_w as f64 * sample_dt_h;

                                    mg.soc = soc;
                                    let dpb = backlight.dpb_factor();
                                    mg.display.dpb_factor = dpb;
                                    mg.display.mie_factor = backlight.mie_factor();
                                    mg.display.hdr_active = dpb > 1.05;
                                }
                            }
                        }
                        prev = Some(cur);
                    }
                }
            }));
        }

        // ── SMC (temps, fans, system power) ──────────────────────────────
        {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let Some(mut smc) = SmcConnection::open().ok() else {
                    // No SMC (a virtual machine, a sandbox): nothing will
                    // ever be read. Say so, or a front end keeps waiting for
                    // the first temperatures and fans.
                    if let Ok(mut mg) = m.lock() {
                        mg.smc = SmcSensors {
                            sampled: true,
                            temps_discovered: true,
                            unavailable: true,
                            ..SmcSensors::default()
                        };
                    }
                    return;
                };
                smc.set_uncategorized_temps(options.uncategorized_temps);
                // Without temperatures the key table is never walked, and
                // `read_temperatures` has no sensors to read.
                let mut disc_handle = options.temperatures.then(|| smc.start_temp_discovery());
                let mut last_at: Option<Instant> = None;
                // SoC energy total at the previous sample, for `vrm_soc_wh`.
                let mut last_soc_all_wh: Option<f64> = None;
                let mut cached_temps = Vec::new();
                let mut cached_fans = Vec::new();
                let mut last_thermal_at: Option<Instant> = None;
                let mut pblr_live = false;
                const THERMAL_REFRESH: Duration = Duration::from_secs(1);

                while stop.is_running() {
                    if let Some(ref h) = disc_handle {
                        if h.is_finished() {
                            if let Some(h) = disc_handle.take() {
                                smc.finish_temp_discovery(h);
                                last_thermal_at = None;
                            }
                        }
                    }
                    let pre_now = Instant::now();
                    if last_thermal_at.is_none_or(|t| pre_now.duration_since(t) >= THERMAL_REFRESH)
                    {
                        cached_temps = smc.read_temperatures();
                        cached_fans = smc.read_fans();
                        last_thermal_at = Some(pre_now);
                    }
                    let backlight = read_backlight(
                        |key| smc.has_key(key).then(|| smc.read_power_opt(key)),
                        &mut pblr_live,
                    );
                    // Which sensors exist is a fact of the key table, apart
                    // from what they read: a backlight that is off reads 0 W
                    // and is still measured (`PBLR` is the exception, see
                    // `read_backlight`). The answers are cached after the
                    // first lookup of each key.
                    let sensors = SmcSensors {
                        sampled: true,
                        // (Not looked for: there is nothing to wait for.)
                        temps_discovered: !options.temperatures || smc.temps_discovered(),
                        unavailable: false,
                        system: smc.has_key("PSTR"),
                        backlight: backlight.is_some(),
                        adapter: smc.has_key("PDTR"),
                        wifi: smc.has_key("wiPm"),
                        usb: smc.has_key("PUSB"),
                        ssd: smc.has_ssd_rail(),
                    };
                    // `None`: no such key, or this one read failed.
                    let pstr = smc.read_power_opt("PSTR");
                    let backlight = backlight.flatten();
                    let adapter = smc.read_power_opt("PDTR");
                    let wifi = smc.read_power_opt("wiPm");
                    let usb = smc.read_power_opt("PUSB");
                    let rails = smc.read_power_rails();
                    let now = Instant::now();
                    let dt_h = last_at
                        .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                        .unwrap_or(0.0);
                    last_at = Some(now);

                    if let Ok(mut mg) = m.lock() {
                        mg.temperatures.clone_from(&cached_temps);
                        mg.fans.clone_from(&cached_fans);
                        mg.smc_rails = rails;
                        mg.smc = sensors;
                        // A read that failed keeps the value before it, so
                        // one missed call is not a sample of 0 W. A sensor
                        // this Mac lacks never had a value and stays at 0.
                        let backlight_power = backlight.unwrap_or(mg.backlight_power_w);
                        let adapter_power = adapter.unwrap_or(mg.adapter_power_w);
                        let wifi_power = wifi.unwrap_or(mg.wifi_power_w);
                        let usb_power_smc = usb.unwrap_or(mg.usb_power_smc_w);
                        // The system total is `PSTR` as read. Only a Mac
                        // without that key falls back to the SoC total. (The
                        // larger of the two per sample would not be `PSTR`:
                        // the two are sampled by different threads, and
                        // taking the maximum adds their phase lag as energy.)
                        let sys_power = if sensors.system {
                            pstr.unwrap_or(mg.sys_power_w)
                        } else {
                            mg.soc.total_w
                        };
                        let vrm_known = mg.vrm_loss_known();
                        let rail_5v_io_w = mg.rail_5v_io_w();
                        let (fans_eff_w, fans_measured) = mg.effective_fans_w();
                        let soc_all_wh = mg.cumulative.soc_all_wh();
                        let soc_gained_wh = last_soc_all_wh.map_or(0.0, |last| soc_all_wh - last);
                        last_soc_all_wh = Some(soc_all_wh);
                        if dt_h > 0.0 {
                            let sr = mg.smc_rails.clone();
                            // (id, modelled W, measured-or-modelled W) per fan
                            let fans: Vec<(usize, f64, f64)> = mg
                                .fans
                                .iter()
                                .map(|f| {
                                    let modelled = f.estimated_power_w as f64;
                                    let effective = f.smc_power_w.map_or(modelled, f64::from);
                                    (f.id as usize, modelled, effective)
                                })
                                .collect();
                            let c = &mut mg.cumulative;
                            c.sys_wh += sys_power as f64 * dt_h;
                            c.backlight_wh += backlight_power as f64 * dt_h;
                            c.adapter_smc_wh += adapter_power as f64 * dt_h;
                            c.wifi_smc_wh += wifi_power as f64 * dt_h;
                            c.usb_smc_wh += usb_power_smc as f64 * dt_h;
                            // Per fan by its id, not by its place in the
                            // list: a fan whose read failed is missing from
                            // one sample and must find its own total again.
                            for &(id, modelled, effective) in &fans {
                                c.fans_wh += modelled * dt_h;
                                CumulativeTotals::add_to_slot(
                                    &mut c.per_fan_wh,
                                    id,
                                    modelled * dt_h,
                                );
                                if fans_measured {
                                    CumulativeTotals::add_to_slot(
                                        &mut c.per_fan_smc_wh,
                                        id,
                                        effective * dt_h,
                                    );
                                }
                            }
                            if fans_measured {
                                c.fans_smc_wh += fans_eff_w as f64 * dt_h;
                            }
                            // VRM loss = input energy − SoC energy over the
                            // same time. Both sides run only while the loss
                            // is known, so a period without all SoC rails
                            // adds to neither and cannot turn into "loss".
                            if vrm_known && sr.vrm_input_w > 0.0 {
                                c.vrm_input_wh += sr.vrm_input_w as f64 * dt_h;
                                c.vrm_soc_wh += soc_gained_wh.max(0.0);
                                c.vrm_psvr_wh += sr.soc_vrm_w as f64 * dt_h;
                                c.vrm_3v8_wh += sr.mvr_3v8_w as f64 * dt_h;
                                c.vrm_ppmc_wh += sr.pmic_master_w as f64 * dt_h;
                                c.vrm_ppsc_wh += sr.pmic_slave_w as f64 * dt_h;
                            }
                            c.rail_5v_io_wh += rail_5v_io_w as f64 * dt_h;
                            c.ssd_smc_wh += sr.ssd_rail_w as f64 * dt_h;
                            c.ssd_bank0_wh += sr.ssd_bank0_w as f64 * dt_h;
                            c.ssd_bank1_wh += sr.ssd_bank1_w as f64 * dt_h;
                            if let Some(kw) = sr.keyboard_rail_w {
                                c.keyboard_smc_wh += kw as f64 * dt_h;
                            }
                            if let Some(aw) = sr.audio_rail_w {
                                c.audio_smc_wh += aw as f64 * dt_h;
                            }
                        }
                        mg.sys_power_w = sys_power;
                        mg.backlight_power_w = backlight_power;
                        mg.adapter_power_w = adapter_power;
                        mg.wifi_power_w = wifi_power;
                        mg.usb_power_smc_w = usb_power_smc;
                    }
                    if !stop.wait(dt) {
                        break;
                    }
                }
                if let Some(h) = disc_handle.take() {
                    if h.is_finished() {
                        smc.finish_temp_discovery(h);
                    }
                }
            }));
        }

        // ── System stats (CPU usage, memory, GPU utilisation) ────────────
        {
            let m = shared.clone();
            let mut reader = SystemStatsReader::default();
            let mut gpu_filter = GpuCollisionFilter::default();
            spawn_periodic(&mut handles, &stop, dt, move || {
                let stats = reader.read();
                if let Ok(mut mg) = m.lock() {
                    mg.cpu_usage_pct = stats.cpu_usage_pct;
                    mg.mem_used_gb = stats.mem_used_gb;
                    mg.swap_in_bps = stats.swap_in_bps;
                    mg.swap_out_bps = stats.swap_out_bps;
                    mg.mem_pressure = stats.mem_pressure;
                    mg.thermal_pressure = stats.thermal_pressure;
                    if let Some((renderer, tiler)) =
                        gpu_filter.accept(stats.gpu_util, mg.soc.gpu_util_device)
                    {
                        mg.soc.gpu_util_renderer = renderer;
                        mg.soc.gpu_util_tiler = tiler;
                    }
                }
            });
        }

        // ── Battery + Adapter + USB PowerOut (single AppleSmartBattery read) ──
        if options.peripherals {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let mut power_sma = crate::sma::TimeSma::new(300.0);
                // Direction of the last non-zero battery current.
                let mut was_charging: Option<bool> = None;
                let mut last_port_w: std::collections::HashMap<u32, (f32, Instant)> =
                    std::collections::HashMap::new();
                const PORT_W_GRACE: Duration = Duration::from_secs(8);
                let mut last_at: Option<Instant> = None;

                while stop.is_running() {
                    let (mut b, adapter, mut usb_ports) = battery::read_power_delivery_snapshot();
                    let now = Instant::now();
                    let dt_h = last_at
                        .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                        .unwrap_or(0.0);
                    last_at = Some(now);

                    // Bridge transient PowerOutDetails gaps during USB-PD renegotiation
                    let live: std::collections::HashSet<u32> =
                        usb_ports.iter().map(|p| p.port_index).collect();
                    last_port_w.retain(|k, _| live.contains(k));
                    for p in usb_ports.iter_mut() {
                        if p.power_w > 0.0 {
                            last_port_w.insert(p.port_index, (p.power_w, now));
                        } else if let Some(&(w, t)) = last_port_w.get(&p.port_index) {
                            if now.duration_since(t) <= PORT_W_GRACE {
                                p.power_w = w;
                            }
                        }
                    }

                    // `b.drain_w` stays what the gauge measured (V × I): it is
                    // what `--json` documents and what the session energy
                    // integrates. The sign of the current is the direction of
                    // the flow; an attached adapter does not imply charging.
                    let charging = if b.drain_w < 0.0 {
                        Some(true)
                    } else if b.drain_w > 0.0 {
                        Some(false)
                    } else {
                        None
                    };
                    if b.present {
                        if let Some(now_charging) = charging {
                            // The average of the other direction says nothing
                            // about how fast this one empties or fills.
                            if was_charging.is_some_and(|was| was != now_charging) {
                                power_sma.clear();
                            }
                            was_charging = Some(now_charging);
                        }
                        power_sma.push(b.drain_w.abs() as f32);
                    }
                    if b.present && b.time_remaining_min <= 0 && b.capacity_wh > 0.0 {
                        let avg_power = power_sma.get() as f64;
                        if avg_power > 0.5 {
                            let remaining_wh = b.capacity_wh * b.percent / 100.0;
                            match charging {
                                Some(true) => {
                                    let to_full_wh = b.capacity_wh - remaining_wh;
                                    b.time_remaining_min = (to_full_wh / avg_power * 60.0) as i64;
                                }
                                Some(false) => {
                                    b.time_remaining_min = (remaining_wh / avg_power * 60.0) as i64;
                                }
                                None => {}
                            }
                        }
                    }

                    if let Ok(mut mg) = m.lock() {
                        if dt_h > 0.0 && b.present {
                            if b.drain_w < 0.0 {
                                mg.cumulative.battery_charged_wh += (-b.drain_w) * dt_h;
                            } else if b.drain_w > 0.0 {
                                mg.cumulative.battery_drained_wh += b.drain_w * dt_h;
                            }
                        }
                        mg.battery = b;
                        mg.adapter = adapter;
                        let usb_out_w = usb_ports.iter().fold(0.0, |w, p| w + p.power_w);
                        mg.cumulative.usb_out_wh += usb_out_w as f64 * dt_h;
                        mg.usb_power_out_w = usb_out_w;
                        mg.usb_power_per_port = usb_ports;
                    }
                    if !stop.wait(dt) {
                        break;
                    }
                }
            }));
        }

        // ── Display brightness + class/refresh/ProMotion ─────────────────
        if options.peripherals {
            let m = shared.clone();
            let cal_max_ma = read_backlight_max_current_ma();
            let panel_class = classify_panel(max_nits);
            let supports_promotion = read_supports_promotion();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                // Cache static physical geometry per display ID so scaled modes
                // ("More Space") don't enumerate all CGDisplayModes every tick.
                let mut cached_geom: Option<(u32, (u32, u32), f32)> = None;
                let mut cached_preset: Option<(Instant, Option<DisplayPreset>)> = None;
                let mut cached_battery_dim: Option<(Instant, bool)> = None;
                let mut last_at: Option<Instant> = None;

                while stop.is_running() {
                    let brightness = read_display_brightness();
                    let panel_nits =
                        read_panel_nits().filter(|&nits| panel_nits_plausible(nits, max_nits));
                    let backlight_current = read_backlight_current();
                    let refresh_hz = read_display_refresh_hz();
                    let p_now = Instant::now();
                    let preset = match &cached_preset {
                        Some((ts, val)) if p_now.duration_since(*ts) < Duration::from_secs(2) => {
                            val.clone()
                        }
                        _ => {
                            let fresh = read_display_preset();
                            cached_preset = Some((p_now, fresh.clone()));
                            fresh
                        }
                    };
                    // An unreadable setting counts as on, the macOS default
                    // on battery-powered Macs.
                    let battery_dim_setting = match cached_battery_dim {
                        Some((ts, on)) if p_now.duration_since(ts) < Duration::from_secs(10) => on,
                        _ => {
                            let on = read_battery_dim_enabled().unwrap_or(true);
                            cached_battery_dim = Some((p_now, on));
                            on
                        }
                    };
                    // SAFETY: takes no arguments and returns an ID.
                    let display_id = unsafe { CGMainDisplayID() };
                    let (pixel_size, diag_inches) = match cached_geom {
                        Some((id, px, diag)) if id == display_id && px != (0, 0) => (px, diag),
                        _ => {
                            let px = read_display_native_pixel_size().unwrap_or_default();
                            // SAFETY: takes a display ID by value and returns
                            // a `CGSize` (zeros for an ID it doesn't know).
                            let size_mm = unsafe { CGDisplayScreenSize(display_id) };
                            let diag_mm = (size_mm.width.powi(2) + size_mm.height.powi(2)).sqrt();
                            let diag = (diag_mm / 25.4 * 10.0).round() as f32 / 10.0;
                            cached_geom = Some((display_id, px, diag));
                            (px, diag)
                        }
                    };
                    let now = Instant::now();
                    let dt_h = last_at
                        .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                        .unwrap_or(0.0);
                    last_at = Some(now);

                    if let Ok(mut mg) = m.lock() {
                        mg.published.display = true;
                        mg.display.panel_nits = panel_nits;
                        if let Some(br) = brightness {
                            mg.display.available = true;
                            mg.display.brightness_pct = br * 100.0;
                            mg.display.max_nits = max_nits;
                            let sdr_cap = if mg.display.preset_max_sdr_nits > 0.0 {
                                mg.display.preset_max_sdr_nits
                            } else {
                                max_nits
                            };
                            let hdr_cap = if mg.display.preset_max_hdr_nits > 0.0 {
                                mg.display.preset_max_hdr_nits.max(sdr_cap)
                            } else {
                                sdr_cap
                            };
                            mg.display.peak_nits = hdr_cap;
                            mg.display.nits = br * hdr_cap;
                            mg.display.panel_class = panel_class;
                            mg.display.refresh_hz = refresh_hz;
                            mg.display.supports_promotion = supports_promotion;
                            if let Some(p) = preset {
                                mg.display.preset_name = p.name;
                                mg.display.preset_max_sdr_nits = p.max_sdr_nits;
                                mg.display.preset_max_hdr_nits = p.max_hdr_nits;
                                mg.display.preset_max_edr_headroom = p.max_edr_headroom;
                            }
                            let on_battery = mg.battery.present && !mg.battery.external_connected;
                            mg.display.estimated_power_w = backlight_estimate_w(
                                panel_nits,
                                max_nits,
                                backlight_current,
                                cal_max_ma,
                                br,
                                battery_dim_setting && on_battery,
                            );
                            (mg.display.width_px, mg.display.height_px) = pixel_size;
                            mg.display.diagonal_inches = diag_inches;
                        } else {
                            mg.display.brightness_pct = 0.0;
                            mg.display.estimated_power_w = 0.0;
                            mg.display.nits = 0.0;
                            mg.display.available = false;
                        }
                        if dt_h > 0.0 {
                            mg.cumulative.display_est_wh +=
                                mg.display.estimated_power_w as f64 * dt_h;
                        }
                    }
                    if !stop.wait(dt) {
                        break;
                    }
                }
            }));
        }

        // ── Keyboard backlight ───────────────────────────────────────────
        if options.peripherals {
            let m = shared.clone();
            let mut kbd_reader = KeyboardBrightnessReader::default();
            let mut last_at: Option<Instant> = None;
            spawn_periodic(&mut handles, &stop, dt, move || {
                let now = Instant::now();
                let dt_h = last_at
                    .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                    .unwrap_or(0.0);
                last_at = Some(now);
                // `None`: this Mac has no keyboard backlight to read.
                let kbd_level = kbd_reader.read();
                if let Ok(mut mg) = m.lock() {
                    mg.published.keyboard = true;
                    if let Some(kbd_level) = kbd_level {
                        let est_w = kbd_level * MAX_KEYBOARD_W;
                        mg.keyboard.brightness_pct = kbd_level * 100.0;
                        mg.keyboard.estimated_power_w = est_w;
                        if dt_h > 0.0 {
                            mg.cumulative.keyboard_wh += est_w as f64 * dt_h;
                        }
                    }
                }
            });
        }

        // ── Audio ────────────────────────────────────────────────────────
        if options.peripherals {
            let m = shared.clone();
            let full_assertions = options.full_power_assertions;
            let mut last_at: Option<Instant> = None;
            spawn_periodic(&mut handles, &stop, dt, move || {
                let now = Instant::now();
                let dt_h = last_at
                    .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                    .unwrap_or(0.0);
                last_at = Some(now);

                let (active, playing, sleep_asserts) = if full_assertions {
                    let (a, p) = m
                        .lock()
                        .ok()
                        .filter(|mg| !mg.power_assertions.is_empty())
                        .map(|mg| detect_audio_from_assertions(&mg.power_assertions))
                        .unwrap_or_else(peripherals::read_audio_assertion_flags);
                    (a, p, None)
                } else {
                    let (a, p, sa) = peripherals::read_audio_and_sleep_assertions();
                    (a, p, Some(sa))
                };
                let audio = build_audio_info(active, playing);
                if let Ok(mut mg) = m.lock() {
                    if dt_h > 0.0 {
                        mg.cumulative.audio_wh += audio.estimated_power_w as f64 * dt_h;
                    }
                    mg.published.audio = true;
                    mg.audio = audio;
                    if let Some(sa) = sleep_asserts {
                        mg.power_assertions = sa;
                    }
                }
            });
        }

        // ── Network counters ─────────────────────────────────────────────
        if options.peripherals {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                // The counters are read every `poll`, however long the
                // sampling interval is (see `NET_COUNTERS_POLL`); what the
                // reads add up to is published once per interval, so the
                // rates are still averages over the interval.
                let poll = net_counters_poll_period(dt);
                let mut prev: Option<io_counters::NetCounters> = None;
                let mut window = NetByteWindow::default();
                let mut window_started = Instant::now();
                while stop.is_running() {
                    let cur = io_counters::read_net_counters();
                    let now = Instant::now();
                    if let Some(ref prev_counters) = prev {
                        let (eth_iface, wifi_iface) = m
                            .lock()
                            .map(|mg| {
                                (
                                    mg.ethernet.interface_name.clone(),
                                    mg.wifi.interface_name.clone(),
                                )
                            })
                            .unwrap_or_default();
                        window.add(prev_counters, &cur, &eth_iface, &wifi_iface);
                    } else {
                        window_started = now;
                    }
                    prev = Some(cur);

                    let elapsed = now.duration_since(window_started);
                    // Half a poll of slack: the sleeps are not exact, and the
                    // read that completes an interval must not be put off to
                    // the next poll for arriving a millisecond early.
                    if elapsed + poll / 2 >= dt {
                        let dt_s = elapsed.as_secs_f64();
                        if let Ok(mut mg) = m.lock() {
                            mg.network = window.all.rates(dt_s);
                            mg.eth_network = window.eth.rates(dt_s);
                            mg.wifi_network = window.wifi.rates(dt_s);
                            let c = &mut mg.cumulative;
                            c.eth_down_bytes += window.eth.bytes_in;
                            c.eth_up_bytes += window.eth.bytes_out;
                            c.wifi_down_bytes += window.wifi.bytes_in;
                            c.wifi_up_bytes += window.wifi.bytes_out;
                        }
                        window = NetByteWindow::default();
                        window_started = now;
                    }
                    if !stop.wait(poll) {
                        break;
                    }
                }
            }));
        }

        // ── USB enumeration (+ optional full power assertions) ───────────
        if options.peripherals {
            let m = shared.clone();
            let full_assertions = options.full_power_assertions;
            let mut prev_usb_bytes: std::collections::HashMap<u32, (u64, u64, Instant)> =
                std::collections::HashMap::new();
            let mut last_at: Option<Instant> = None;
            spawn_periodic(&mut handles, &stop, dt, move || {
                let usb = peripherals::list_usb_devices();
                let asserts = if full_assertions {
                    Some(peripherals::list_power_assertions())
                } else {
                    None
                };
                let now = Instant::now();
                let dt_h = last_at
                    .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                    .unwrap_or(0.0);
                last_at = Some(now);

                let live_locs: std::collections::HashSet<u32> = usb
                    .iter()
                    .map(|d| d.location_id)
                    .filter(|&loc| loc != 0)
                    .collect();
                prev_usb_bytes.retain(|loc, _| live_locs.contains(loc));

                if let Ok(mut mg) = m.lock() {
                    let (port_power, orphan_ports) =
                        assign_usb_port_power(&mg.usb_power_per_port, &usb);
                    mg.cumulative
                        .usb_device_rates
                        .retain(|loc, _| live_locs.contains(loc));

                    for (i, d) in usb.iter().enumerate() {
                        let watts = port_power[i]
                            .unwrap_or(d.power_ma.unwrap_or(0) as f32 * 5.0 / 1000.0)
                            as f64;
                        if d.location_id != 0 {
                            if dt_h > 0.0 {
                                *mg.cumulative
                                    .usb_device_wh
                                    .entry(d.location_id)
                                    .or_default() += watts * dt_h;
                            }
                            if let Some(&(pr, pw, pt)) = prev_usb_bytes.get(&d.location_id) {
                                let dt_s = now.duration_since(pt).as_secs_f64();
                                if (pr > 0 || pw > 0) && dt_s > 0.001 {
                                    mg.cumulative.usb_device_rates.insert(
                                        d.location_id,
                                        (
                                            d.bytes_read.saturating_sub(pr) as f64 / dt_s,
                                            d.bytes_written.saturating_sub(pw) as f64 / dt_s,
                                        ),
                                    );
                                }
                            }
                            prev_usb_bytes
                                .insert(d.location_id, (d.bytes_read, d.bytes_written, now));
                        }
                    }
                    if dt_h > 0.0 {
                        for &pi in &orphan_ports {
                            let port = &mg.usb_power_per_port[pi];
                            let (port_index, power_w) = (port.port_index, port.power_w);
                            *mg.cumulative.usb_port_wh.entry(port_index).or_default() +=
                                power_w as f64 * dt_h;
                        }
                    }

                    mg.usb_devices = usb;
                    if let Some(a) = asserts {
                        mg.power_assertions = a;
                    }
                }
            });
        }

        // ── Bluetooth (sleeps full 10 s; StopSignal wakes immediately on Drop)
        if options.peripherals {
            let m = shared.clone();
            spawn_periodic(
                &mut handles,
                &stop,
                peripherals::BLUETOOTH_POLL_PERIOD,
                move || {
                    let devs = peripherals::read_bluetooth_devices();
                    let pw: f32 = devs.len() as f32 * BT_PERIPHERAL_W;
                    if let Ok(mut mg) = m.lock() {
                        mg.bluetooth_devices = devs;
                        mg.bluetooth_power_w = pw;
                    }
                },
            );
        }

        // ── WiFi + Ethernet (also integrates WiFi & BT estimated Wh every dt)
        if options.peripherals {
            let m = shared.clone();
            let mut wifi_reader = peripherals::WifiReader::default();
            let resolve_ssid = options.wifi_ssid;
            let mut last_at: Option<Instant> = None;
            let wifi_dt = dt.max(Duration::from_secs(1));
            spawn_periodic(&mut handles, &stop, wifi_dt, move || {
                let wifi = wifi_reader.read_with_ssid(resolve_ssid);
                let ethernet = peripherals::read_ethernet_info(&wifi.interface_name);
                let now = Instant::now();
                let dt_h = last_at
                    .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                    .unwrap_or(0.0);
                last_at = Some(now);
                if let Ok(mut mg) = m.lock() {
                    if dt_h > 0.0 {
                        mg.cumulative.wifi_est_wh += wifi.estimated_power_w as f64 * dt_h;
                        mg.cumulative.bluetooth_wh += mg.bluetooth_power_w as f64 * dt_h;
                    }
                    mg.wifi = wifi;
                    mg.ethernet = ethernet;
                }
            });
        }

        // ── Disk I/O → SSD power estimation (IORegistry counters, no subprocess)
        {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let mut prev = io_counters::read_disk_counters();
                let mut prev_time = Instant::now();
                while stop.wait(dt) {
                    let cur = io_counters::read_disk_counters();
                    let now = Instant::now();
                    let dt_s = now.duration_since(prev_time).as_secs_f64();
                    let dr_delta = cur.0.saturating_sub(prev.0);
                    let dw_delta = cur.1.saturating_sub(prev.1);
                    let disk = io_counters::compute_disk_rates(&prev, &cur, dt_s);
                    let total_bps = disk.read_bytes_per_sec + disk.write_bytes_per_sec;
                    let max_bps = 3_000.0 * 1024.0 * 1024.0;
                    let utilization = (total_bps / max_bps).clamp(0.0, 1.0) as f32;
                    let power = SSD_IDLE_W + utilization * (SSD_MAX_ACTIVE_W - SSD_IDLE_W);
                    if let Ok(mut mg) = m.lock() {
                        mg.disk = disk;
                        mg.ssd_power_w = power;
                        mg.cumulative.disk_read_bytes += dr_delta;
                        mg.cumulative.disk_write_bytes += dw_delta;
                        mg.cumulative.ssd_wh += power as f64 * (dt_s / 3600.0);
                    }
                    prev = cur;
                    prev_time = now;
                }
            }));
        }

        // ── Per-process energy + Disk/Network I/O ────────────────────────
        {
            use crate::process_power::{
                read_gpu_clients, read_window_context_by_pid, ProcessHwContext, ProcessScanner,
                ProcessTracker, WindowContext, NET_COUNTERS_REFRESH,
            };
            #[derive(Default, Clone)]
            struct SlowProcSnapshot {
                net_snap: io_counters::ProcNetSnapshot,
                net_read_at: Option<Instant>,
                win_ctx: std::collections::HashMap<i32, WindowContext>,
            }
            let slow_proc_ctx = Arc::new(Mutex::new(SlowProcSnapshot::default()));

            // Run slower `nettop` subprocess + CoreGraphics/SkyLight window scan on
            // their own 2s helper thread so the 250ms `rusage` process loop never stalls!
            // (Not started when neither of the two is asked for.)
            let (net_counters, windows) = (options.process_net_counters, options.process_windows);
            if net_counters || windows {
                let slow_out = slow_proc_ctx.clone();
                let stop_slow = stop.clone();
                let slow_period = NET_COUNTERS_REFRESH.max(dt);
                handles.push(std::thread::spawn(move || {
                    let mut slow_iter = 0u64;
                    let mut cached_win = std::collections::HashMap::new();
                    while stop_slow.is_running() {
                        let fresh_snap = net_counters
                            .then(io_counters::read_proc_net_snapshot)
                            .flatten();
                        let fresh_stamp = Instant::now();
                        if windows && slow_iter.is_multiple_of(2) {
                            cached_win = read_window_context_by_pid();
                        }
                        slow_iter = slow_iter.wrapping_add(1);
                        if let Ok(mut guard) = slow_out.lock() {
                            // A `nettop` run that failed publishes nothing:
                            // the last good snapshot and its time stand, so
                            // the tracker sees no new reading rather than a
                            // reading in which every connection has closed.
                            if let Some(snap) = fresh_snap {
                                guard.net_snap = snap;
                                guard.net_read_at = Some(fresh_stamp);
                            }
                            guard.win_ctx.clone_from(&cached_win);
                        }
                        if !stop_slow.wait(slow_period) {
                            break;
                        }
                    }
                }));
            }

            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let mut scanner = ProcessScanner::default();
                let mut tracker = ProcessTracker::default();
                // The resolver starts its worker thread, and with it the DNS
                // lookups, on first use: it is not touched without endpoints.
                let endpoints = options.process_net_endpoints && options.process_net_counters;
                let dns = endpoints.then(|| {
                    if options.dns_lookups {
                        io_counters::DnsResolver::global()
                    } else {
                        io_counters::DnsResolver::offline()
                    }
                });

                while stop.is_running() {
                    let (scan, unreadable) = scanner.scan();
                    let fast_sockets = if endpoints {
                        let fast_pids = tracker.fast_socket_candidate_pids(&scan);
                        io_counters::read_fast_sockets_for_pids(&fast_pids, dns)
                    } else {
                        std::collections::HashMap::new()
                    };
                    let gpu_clients = read_gpu_clients();
                    let now = Instant::now();
                    let SlowProcSnapshot {
                        net_snap,
                        net_read_at,
                        win_ctx,
                    } = slow_proc_ctx
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();

                    let (soc_cpu_w, soc_gpu_w, soc_dram_w, ssd_w, total_busy_cores, mem_used_bytes) = m
                        .lock()
                        .map(|mg| {
                            let busy: f64 =
                                mg.cpu_usage_pct.iter().map(|&p| p as f64 / 100.0).sum();
                            let mem_b =
                                (mg.mem_used_gb.max(0.0) as f64 * 1024.0 * 1024.0 * 1024.0) as u64;
                            (
                                mg.soc.cpu_w,
                                mg.soc.gpu_w,
                                mg.soc.dram_w,
                                mg.effective_ssd_w().0,
                                busy,
                                mem_b,
                            )
                        })
                        .unwrap_or((0.0, 0.0, 0.0, 0.0, 0.0, 0));

                    // Until the first `nettop` run has answered there is no
                    // snapshot (`net_read_at` is `None`, the totals are
                    // empty); `with_net_snapshot` then passes no socket list
                    // either, so that the tracker does not take "not read
                    // yet" for "no traffic so far".
                    let report = tracker.update_full(
                        &scan,
                        &net_snap.totals,
                        ProcessHwContext {
                            gpu_clients: Some(&gpu_clients),
                            windows: Some(&win_ctx),
                            fast_sockets: endpoints.then_some(&fast_sockets),
                            dns,
                            skip_net_endpoints: !endpoints,
                            soc_cpu_w,
                            soc_gpu_w,
                            soc_dram_w,
                            ssd_w,
                            total_busy_cores,
                            mem_used_bytes,
                            unreadable_count: unreadable,
                            scan_abstime: Some(scanner.scan_began_abstime()),
                            ..Default::default()
                        }
                        .with_net_snapshot(&net_snap, net_read_at, endpoints),
                        now,
                    );

                    let cands_arc = Arc::new(report.candidates);
                    if let Ok(mut mg) = m.lock() {
                        mg.unreadable_process_count = unreadable;
                        mg.all_procs_power_w = report.total_power_w;
                        mg.all_procs_energy_mj = report.total_energy_mj;
                        mg.all_procs_disk_bps = report.total_disk_bps;
                        mg.all_procs_disk_bytes = report.total_disk_bytes;
                        mg.all_procs_net_bps = report.total_net_bps;
                        mg.all_procs_net_bytes = report.total_net_bytes;
                        mg.all_procs_wakeups_per_sec = report.total_wakeups_per_sec;
                        mg.all_procs_wakeups = report.total_wakeups;
                        mg.all_procs_mem_bytes = report.total_mem_bytes;
                        mg.all_procs_mem_delta_bps = report.total_mem_delta_bps;
                        mg.top_processes = report.processes;
                        mg.process_candidates = cands_arc;
                    }

                    if !stop.wait(dt) {
                        break;
                    }
                }
            }));
        }

        Self {
            shared,
            static_snapshot,
            stop,
            handles,
        }
    }

    /// The list of all tracked processes as last published
    /// (`Metrics::process_candidates`), without copying the rest of a
    /// snapshot. The same `Arc` until the process thread publishes again.
    pub fn processes(&self) -> Arc<Vec<crate::types::ProcessPower>> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .process_candidates
            .clone()
    }

    /// Return a snapshot of the current metrics (non-blocking).
    pub fn snapshot(&self) -> Metrics {
        let mut m = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        m.gpu_cores = self.static_snapshot.gpu_cores;
        m.dram_gb = self.static_snapshot.dram_gb;
        m.ssd_model = self.static_snapshot.ssd_model.clone();
        m.cpu_tier_names = self.static_snapshot.cpu_tier_names.clone();
        m.cpu_high_tier = self.static_snapshot.cpu_high_tier.clone();
        m.sources = m.source_states();
        m
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.stop();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_period_never_goes_below_the_floor() {
        // 0 used to reach `thread::sleep(ZERO)` and spin every source thread.
        assert_eq!(sampling_period(0), Duration::from_millis(MIN_INTERVAL_MS));
        assert_eq!(sampling_period(99), Duration::from_millis(MIN_INTERVAL_MS));
        assert_eq!(sampling_period(100), Duration::from_millis(100));
        assert_eq!(sampling_period(1000), Duration::from_millis(1000));
    }

    #[test]
    fn interface_counters_are_read_at_least_twice_a_second() {
        let ms = Duration::from_millis;
        assert_eq!(net_counters_poll_period(ms(100)), ms(100));
        assert_eq!(net_counters_poll_period(ms(250)), ms(250));
        assert_eq!(net_counters_poll_period(ms(500)), ms(500));
        assert_eq!(net_counters_poll_period(ms(1000)), ms(500));
        assert_eq!(net_counters_poll_period(ms(60_000)), ms(500));
    }

    /// Counters of `en0` (in, out) and of `en7` (in) after `bytes` each,
    /// as the 32-bit numbers the kernel reports.
    fn wrapped_counters(
        en0_in: u64,
        en0_out: u64,
        en7_in: u64,
        packets: u32,
    ) -> io_counters::NetCounters {
        let counters = |bytes_in: u64, bytes_out: u64| io_counters::IfCounters {
            bytes_in: bytes_in as u32,
            bytes_out: bytes_out as u32,
            packets_in: packets,
            packets_out: packets,
        };
        [
            ("en0".to_string(), counters(en0_in, en0_out)),
            ("en7".to_string(), counters(en7_in, 0)),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn a_fast_link_over_a_long_interval_is_counted_in_full() {
        // 10 Gbit/s down for one `--interval 60000`: 75 GB, more than 17
        // times around a 32-bit counter. Read every half second, each step
        // is 625 MB and nothing is lost.
        const STEP: u64 = 625_000_000;
        const READS: u64 = 120;
        let mut window = NetByteWindow::default();
        let first = wrapped_counters(0, 0, 0, 0);
        let mut prev = first.clone();
        for read in 1..=READS {
            let cur = wrapped_counters(read * STEP, read * 1_000, read * 10, read as u32);
            window.add(&prev, &cur, "en7", "en0");
            prev = cur;
        }
        assert_eq!(
            window.wifi,
            NetBytes {
                bytes_in: READS * STEP,
                bytes_out: 120_000
            }
        );
        assert_eq!(
            window.eth,
            NetBytes {
                bytes_in: 1_200,
                bytes_out: 0
            }
        );
        assert_eq!(window.all.bytes_in, READS * STEP + 1_200);
        let rates = window.wifi.rates(60.0);
        assert_eq!(rates.bytes_in_per_sec, 1_250_000_000.0);
        assert_eq!(rates.bytes_out_per_sec, 2_000.0);

        // The same minute from its two ends alone: all but the remainder of
        // the division by 4 GiB is gone.
        let (ends_only, _) = io_counters::compute_net_deltas_iface(&first, &prev, "en0");
        assert_eq!(ends_only, (READS * STEP) % (1 << 32));
        assert!(ends_only < READS * STEP / 17);
    }

    #[test]
    fn interfaces_that_are_not_named_add_to_the_total_only() {
        let mut window = NetByteWindow::default();
        window.add(
            &wrapped_counters(0, 0, 0, 0),
            &wrapped_counters(500, 300, 70, 1),
            "",
            "",
        );
        assert_eq!(
            window.all,
            NetBytes {
                bytes_in: 570,
                bytes_out: 300
            }
        );
        assert_eq!(
            (window.eth, window.wifi),
            (NetBytes::default(), NetBytes::default())
        );
        // No time, no rate.
        assert_eq!(window.all.rates(0.0).bytes_in_per_sec, 0.0);
    }

    #[test]
    fn gpu_filter_publishes_real_readings() {
        let mut filter = GpuCollisionFilter::default();
        assert_eq!(filter.accept((24, 17, 10), 22), Some((17, 10)));
        // Busy device with an idle renderer and tiler is a reading too.
        assert_eq!(filter.accept((30, 0, 0), 30), Some((0, 0)));
    }

    #[test]
    fn gpu_filter_keeps_last_values_when_a_read_collides() {
        let mut filter = GpuCollisionFilter::default();
        assert_eq!(filter.accept((0, 0, 0), 22), None);
        assert_eq!(filter.accept((0, 0, 0), GPU_BUSY_MIN_PCT), None);
    }

    #[test]
    fn gpu_filter_publishes_zeros_of_an_idle_gpu() {
        let mut filter = GpuCollisionFilter::default();
        assert_eq!(filter.accept((0, 0, 0), 0), Some((0, 0)));
        assert_eq!(filter.accept((0, 0, 0), GPU_BUSY_MIN_PCT - 1), Some((0, 0)));
    }

    #[test]
    fn gpu_filter_gives_up_on_a_long_run_of_collisions() {
        let mut filter = GpuCollisionFilter::default();
        for _ in 0..GPU_MAX_BRIDGED_READS {
            assert_eq!(filter.accept((0, 0, 0), 40), None);
        }
        // The kept values are too old by now: say "no data" instead.
        assert_eq!(filter.accept((0, 0, 0), 40), Some((0, 0)));
        assert_eq!(filter.accept((0, 0, 0), 40), Some((0, 0)));
        // A real reading starts a fresh run.
        assert_eq!(filter.accept((41, 35, 6), 40), Some((35, 6)));
        assert_eq!(filter.accept((0, 0, 0), 40), None);
    }

    // Counters of an M5 Max with 128 GB as vm_stat printed them, in pages of
    // 16 KiB: Activity Monitor showed 82.3 GiB used while active + inactive +
    // wired + compressor came to 126.3 GiB.
    fn vm_stats_with_file_cache() -> VmStats64 {
        VmStats64 {
            active_count: 3_112_965,
            inactive_count: 3_158_230,
            wire_count: 552_682,
            compressor_page_count: 1_456_189,
            internal_page_count: 3_655_584,
            external_page_count: 2_615_920,
            purgeable_count: 272_722,
            ..Default::default()
        }
    }

    #[test]
    fn mem_used_pages_is_app_memory_plus_wired_plus_compressor() {
        let vm = vm_stats_with_file_cache();
        assert_eq!(
            mem_used_pages(&vm),
            3_655_584 - 272_722 + 552_682 + 1_456_189
        );
        assert_eq!(mem_used_pages(&vm) * 16384 / (1 << 30), 82);
    }

    #[test]
    fn mem_used_pages_does_not_count_file_cache() {
        let mut vm = vm_stats_with_file_cache();
        let used = mem_used_pages(&vm);
        // A large file is read: its pages are file-backed and sit on the
        // active and inactive queues until the kernel needs them back.
        vm.external_page_count += 1_000_000;
        vm.active_count += 400_000;
        vm.inactive_count += 600_000;
        assert_eq!(mem_used_pages(&vm), used);
    }

    #[test]
    fn mem_used_pages_survives_more_purgeable_than_anonymous_pages() {
        let vm = VmStats64 {
            internal_page_count: 10,
            purgeable_count: 25,
            wire_count: 3,
            compressor_page_count: 4,
            ..Default::default()
        };
        assert_eq!(mem_used_pages(&vm), 7);
    }

    // Needs neither the SMC nor IOReport, so it has to pass in a VM too.
    #[test]
    fn system_stats_reader_covers_every_logical_cpu_and_used_memory() {
        let logical_cpus = std::thread::available_parallelism().unwrap().get();
        assert!(logical_cpus > 0);

        let mut reader = SystemStatsReader::default();
        let first = reader.read();
        assert!(
            first.cpu_usage_pct.is_empty(),
            "usage needs two tick readings, got {:?}",
            first.cpu_usage_pct
        );
        assert!(first.mem_used_gb > 0.0, "used memory {}", first.mem_used_gb);

        let second = reader.read();
        assert_eq!(second.cpu_usage_pct.len(), logical_cpus);
        assert!(second
            .cpu_usage_pct
            .iter()
            .all(|pct| (0.0..=100.0).contains(pct)));
        assert!(second.mem_used_gb > 0.0);
    }

    #[test]
    fn cpu_ticks_are_unsigned_and_stay_inside_the_array() {
        // user, system, idle, nice. The idle counter of the second CPU is
        // past 2^31 (248 days at 100 ticks a second): the kernel's
        // `integer_t` array shows it as a negative number.
        let idle: u32 = 0x8000_0010;
        let info = [10, 20, 70, 0, 1, 2, idle as i32, 3];
        assert_eq!(
            cpu_ticks_from_load_info(&info, 2),
            vec![(30, 100), (3, 3 + u64::from(idle) + 3)]
        );

        // A step across 2^31 is an ordinary step, not a jump.
        let before = cpu_ticks_from_load_info(&[5, 5, i32::MAX, 0], 1);
        let after = cpu_ticks_from_load_info(&[10, 10, i32::MIN, 0], 1);
        assert_eq!(after[0].1 - before[0].1, 11);
        assert_eq!(
            compute_cpu_usage(&before, &after),
            vec![10.0 / 11.0 * 100.0]
        );

        // Never more CPUs than asked for, nor than the array holds: a short
        // array gives the whole CPUs in it and nothing for the rest.
        assert_eq!(cpu_ticks_from_load_info(&info, 1).len(), 1);
        assert_eq!(cpu_ticks_from_load_info(&info[..6], 2), vec![(30, 100)]);
        assert!(cpu_ticks_from_load_info(&[], 8).is_empty());
    }

    #[test]
    fn compute_cpu_usage_returns_expected_percentages() {
        let prev = vec![(100, 200), (80, 200)];
        let cur = vec![(150, 300), (100, 200)];
        let usage = compute_cpu_usage(&prev, &cur);
        assert_eq!(usage.len(), 2);
        assert!((usage[0] - 50.0).abs() < 1e-6);
        assert_eq!(usage[1], 0.0);
    }

    #[test]
    fn compute_cpu_usage_handles_counter_reset() {
        let prev = vec![(1000, 2000)];
        let cur = vec![(10, 20)];
        let usage = compute_cpu_usage(&prev, &cur);
        assert_eq!(usage, vec![0.0]);
    }
}
