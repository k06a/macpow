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
/// BT audio device power (headphones, speakers)
pub const BT_AUDIO_DEVICE_W: f32 = 0.05;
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

/// Cached DisplayServices function pointers (loaded once via dlopen).
static DISPLAY_BRIGHTNESS_FN: std::sync::OnceLock<
    Option<unsafe extern "C" fn(u32, *mut f32) -> i32>,
> = std::sync::OnceLock::new();
static DISPLAY_LINEAR_BRIGHTNESS_FN: std::sync::OnceLock<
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

fn load_core_display_fn<T: Copy>(sym_name: &[u8]) -> Option<T> {
    use std::ffi::CStr;
    unsafe {
        let path = CStr::from_bytes_with_nul_unchecked(
            b"/System/Library/Frameworks/CoreDisplay.framework/CoreDisplay\0",
        );
        let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            return None;
        }
        let sym_cstr = CStr::from_bytes_with_nul_unchecked(sym_name);
        let sym = libc::dlsym(handle, sym_cstr.as_ptr());
        if sym.is_null() {
            return None;
        }
        // Don't dlclose — keep the library loaded for the process lifetime
        Some(*(&sym as *const *mut libc::c_void as *const T))
    }
}

fn load_display_brightness_fn() -> Option<unsafe extern "C" fn(u32, *mut f32) -> i32> {
    load_display_services_fn(b"DisplayServicesGetBrightness\0")
}

fn load_display_linear_brightness_fn() -> Option<unsafe extern "C" fn(u32, *mut f32) -> i32> {
    load_display_services_fn(b"DisplayServicesGetLinearBrightness\0")
}

fn load_display_services_fn(sym_name: &[u8]) -> Option<unsafe extern "C" fn(u32, *mut f32) -> i32> {
    use std::ffi::CStr;
    unsafe {
        let path = CStr::from_bytes_with_nul_unchecked(
            b"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices\0",
        );
        let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            return None;
        }
        let sym_cstr = CStr::from_bytes_with_nul_unchecked(sym_name);
        let sym = libc::dlsym(handle, sym_cstr.as_ptr());
        if sym.is_null() {
            return None;
        }
        // Don't dlclose — keep the library loaded for the process lifetime
        Some(std::mem::transmute::<
            *mut libc::c_void,
            unsafe extern "C" fn(u32, *mut f32) -> i32,
        >(sym))
    }
}

/// Read current display brightness (0.0–1.0) via DisplayServices private framework.
pub fn read_display_brightness() -> Option<f32> {
    let get_brightness = (*DISPLAY_BRIGHTNESS_FN.get_or_init(load_display_brightness_fn))?;
    unsafe {
        let display = CGMainDisplayID();
        let mut br: f32 = 0.0;
        let ret = get_brightness(display, &mut br);
        if ret == 0 {
            Some(br.clamp(0.0, 1.0))
        } else {
            None
        }
    }
}

/// Read linear brightness (0.0–1.0) — proportional to actual light output (nits).
/// Unlike GetBrightness (perceptual/gamma-corrected), this is linear:
/// nits ≈ linear_brightness * max_nits_hdr.
pub fn read_display_linear_brightness() -> Option<f32> {
    let get_linear =
        (*DISPLAY_LINEAR_BRIGHTNESS_FN.get_or_init(load_display_linear_brightness_fn))?;
    unsafe {
        let display = CGMainDisplayID();
        let mut lbr: f32 = 0.0;
        let ret = get_linear(display, &mut lbr);
        if ret == 0 {
            Some(lbr.max(0.0))
        } else {
            None
        }
    }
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
    let get_idx = (*CD_GET_ACTIVE_PRESET_FN
        .get_or_init(|| load_core_display_fn(b"CoreDisplay_Display_GetActivePresetIndex\0")))?;
    let copy_preset = (*CD_COPY_PRESET_FN
        .get_or_init(|| load_core_display_fn(b"CoreDisplay_Display_CopyPreset\0")))?;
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

/// Assumed backlight LED string voltage (not exposed by macOS).
const BACKLIGHT_VOLTAGE_V: f32 = 6.0;

/// Read backlight calibration: max current in mA (static, read once).
fn read_backlight_max_current_ma() -> f32 {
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

/// Read real brightness and nits from AppleARMBacklight IODisplayParameters.
/// Returns (brightness_value, brightness_max, millinits_value, millinits_max).
/// More accurate than DisplayServicesGetBrightness: shows real nits after
/// auto-brightness and Apple's SDR/HDR software clamp.
pub fn read_backlight_brightness() -> Option<(i64, i64, i64, i64)> {
    unsafe {
        let matching = IOServiceMatching(b"AppleARMBacklight\0".as_ptr() as *const i8);
        if matching.is_null() {
            return None;
        }
        let mut iter: u32 = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iter) != 0 {
            return None;
        }
        let service = IOIteratorNext(iter);
        if service == 0 {
            IOObjectRelease(iter);
            return None;
        }
        let mut props = std::ptr::null_mut();
        let kr = IORegistryEntryCreateCFProperties(service, &mut props, std::ptr::null(), 0);
        IOObjectRelease(service);
        IOObjectRelease(iter);
        if kr != 0 || props.is_null() {
            return None;
        }
        let dict = props as core_foundation_sys::dictionary::CFDictionaryRef;
        let params = cf_utils::cfdict_get(dict, "IODisplayParameters");
        if params.is_null() {
            cf_utils::cf_release(props as _);
            return None;
        }
        let br = cf_utils::cfdict_get(params as _, "brightness");
        let mn = cf_utils::cfdict_get(params as _, "BrightnessMilliNits");
        let result = if !br.is_null() && !mn.is_null() {
            let br_val = cf_utils::cfdict_get_i64(br as _, "value").unwrap_or(0);
            let br_max = cf_utils::cfdict_get_i64(br as _, "max").unwrap_or(1);
            let mn_val = cf_utils::cfdict_get_i64(mn as _, "value").unwrap_or(0);
            let mn_max = cf_utils::cfdict_get_i64(mn as _, "max").unwrap_or(1);
            Some((br_val, br_max, mn_val, mn_max))
        } else {
            None
        };
        cf_utils::cf_release(props as _);
        result
    }
}

/// Read current BrightnessMicroAmps from AppleARMBacklight IODisplayParameters.
/// Returns (current_ua, max_ua) or None if unavailable.
pub fn read_backlight_current() -> Option<(i64, i64)> {
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;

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
fn read_pwm_table(dict: CFDictionaryRef, total_period: f64) -> Vec<f32> {
    // Use part1 as the primary lookup table — it covers the normal brightness range.
    // Part2 extends to higher nits (different driver mode) and isn't used here.
    let val = unsafe { cf_utils::cfdict_get(dict, "nits-to-pwm-percentage-part1") };
    if val.is_null() {
        return Vec::new();
    }
    let len = unsafe { core_foundation_sys::data::CFDataGetLength(val as _) };
    let ptr = unsafe { core_foundation_sys::data::CFDataGetBytePtr(val as _) };
    if ptr.is_null() || len < 4 {
        return Vec::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let raw: Vec<u32> = bytes
        .chunks(4)
        .filter(|c| c.len() == 4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();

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
    let Some(token) = *TOKEN.get_or_init(|| unsafe {
        let mut tok: libc::c_int = 0;
        let status =
            notify_register_check(c"com.apple.system.thermalpressurelevel".as_ptr(), &mut tok);
        (status == 0).then_some(tok)
    }) else {
        return ThermalPressure::Nominal;
    };
    let mut state: u64 = 0;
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
// const CPU_STATE_NICE: usize = 3;
const CPU_LOAD_FIELDS: usize = 4;

pub fn read_cpu_ticks() -> Vec<(u64, u64)> {
    unsafe {
        let mut ncpu: u32 = 0;
        let mut info: *mut i32 = std::ptr::null_mut();
        let mut count: u32 = 0;
        if host_processor_info(
            mach_host_self(),
            PROCESSOR_CPU_LOAD_INFO,
            &mut ncpu,
            &mut info,
            &mut count,
        ) != 0
        {
            return Vec::new();
        }
        if info.is_null() || ncpu == 0 {
            return Vec::new();
        }
        let result: Vec<(u64, u64)> = (0..ncpu as usize)
            .map(|i| {
                let base = i * CPU_LOAD_FIELDS;
                let user = *info.add(base + CPU_STATE_USER) as u64;
                let sys = *info.add(base + CPU_STATE_SYSTEM) as u64;
                let idle = *info.add(base + CPU_STATE_IDLE) as u64;
                let nice = *info.add(base + 3) as u64;
                let total = user + sys + idle + nice;
                let used = user + sys;
                (used, total)
            })
            .collect();
        vm_deallocate(
            crate::iokit_ffi::mach_task_self(),
            info as usize,
            count as usize * 4,
        );
        result
    }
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
}

impl Default for SamplerOptions {
    fn default() -> Self {
        Self {
            uncategorized_temps: true,
            wifi_ssid: true,
            full_power_assertions: true,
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
        let static_snapshot = StaticSnapshot {
            gpu_cores,
            dram_gb,
            ssd_model,
            cpu_tier_names: crate::topology::tier_names().to_vec(),
            cpu_high_tier: crate::topology::CpuTopology::read().high_tier_mask(),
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
                                    let e_cores: Vec<f32> = soc
                                        .ecpu_clusters
                                        .iter()
                                        .flat_map(|cl| cl.cores.iter().map(|core| core.watts))
                                        .collect();
                                    c.ecpu_cores_wh.resize(e_cores.len(), 0.0);
                                    for (i, w) in e_cores.into_iter().enumerate() {
                                        c.ecpu_cores_wh[i] += w as f64 * sample_dt_h;
                                    }
                                    c.pcpu_cores_wh.resize(soc.pcpu_cluster.cores.len(), 0.0);
                                    for (i, core) in soc.pcpu_cluster.cores.iter().enumerate() {
                                        c.pcpu_cores_wh[i] += core.watts as f64 * sample_dt_h;
                                    }
                                    c.gpu_wh += soc.gpu_w as f64 * sample_dt_h;
                                    c.ane_wh += soc.ane_w as f64 * sample_dt_h;
                                    c.ane_parts_wh.resize(soc.ane_parts.len(), 0.0);
                                    for (i, (_, w)) in soc.ane_parts.iter().enumerate() {
                                        c.ane_parts_wh[i] += *w as f64 * sample_dt_h;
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
                    return;
                };
                smc.set_uncategorized_temps(options.uncategorized_temps);
                let mut disc_handle = Some(smc.start_temp_discovery());
                let mut last_at: Option<Instant> = None;
                let mut cached_temps = Vec::new();
                let mut cached_fans = Vec::new();
                let mut last_thermal_at: Option<Instant> = None;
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
                    let sys_power = smc.read_system_power();
                    let backlight_power = smc
                        .read_f32_opt("PBwo")
                        .or_else(|| smc.read_f32_opt("PDBR"))
                        .unwrap_or(0.0);
                    let adapter_power = smc.read_f32_opt("PDTR").unwrap_or(0.0);
                    let wifi_power = smc.read_f32_opt("wiPm").unwrap_or(0.0);
                    let usb_power_smc = smc.read_f32_opt("PUSB").unwrap_or(0.0);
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
                        let eff_sys = sys_power.max(mg.soc.total_w);
                        let vrm_loss_w = mg.vrm_loss_w();
                        let rail_5v_io_w = mg.rail_5v_io_w();
                        let (fans_eff_w, fans_measured) = mg.effective_fans_w();
                        if dt_h > 0.0 {
                            let sr = mg.smc_rails.clone();
                            let fan_est_sum: f64 =
                                mg.fans.iter().map(|f| f.estimated_power_w as f64).sum();
                            let fan_est_vec: Vec<f64> =
                                mg.fans.iter().map(|f| f.estimated_power_w as f64).collect();
                            let fan_smc_vec: Vec<f64> = mg
                                .fans
                                .iter()
                                .map(|f| f.smc_power_w.unwrap_or(f.estimated_power_w) as f64)
                                .collect();
                            let c = &mut mg.cumulative;
                            c.sys_wh += eff_sys as f64 * dt_h;
                            c.backlight_wh += backlight_power as f64 * dt_h;
                            c.adapter_smc_wh += adapter_power as f64 * dt_h;
                            c.wifi_smc_wh += wifi_power as f64 * dt_h;
                            c.usb_smc_wh += usb_power_smc as f64 * dt_h;
                            c.fans_wh += fan_est_sum * dt_h;
                            c.per_fan_wh.resize(fan_est_vec.len(), 0.0);
                            for (i, w) in fan_est_vec.iter().enumerate() {
                                c.per_fan_wh[i] += w * dt_h;
                            }
                            if fans_measured {
                                c.fans_smc_wh += fans_eff_w as f64 * dt_h;
                                c.per_fan_smc_wh.resize(fan_smc_vec.len(), 0.0);
                                for (i, w) in fan_smc_vec.iter().enumerate() {
                                    c.per_fan_smc_wh[i] += w * dt_h;
                                }
                            }
                            let soc_ready =
                                mg.soc.total_w > 0.0 || !mg.soc.ecpu_clusters.is_empty();
                            let loss_share = if soc_ready && sr.vrm_input_w > 0.0 {
                                (vrm_loss_w / sr.vrm_input_w) as f64
                            } else {
                                0.0
                            };
                            if soc_ready && sr.vrm_input_w > 0.0 {
                                mg.cumulative.vrm_input_wh += sr.vrm_input_w as f64 * dt_h;
                            }
                            let c = &mut mg.cumulative;
                            c.vrm_psvr_wh += sr.soc_vrm_w as f64 * loss_share * dt_h;
                            c.vrm_3v8_wh += sr.mvr_3v8_w as f64 * loss_share * dt_h;
                            c.vrm_ppmc_wh += sr.pmic_master_w as f64 * loss_share * dt_h;
                            c.vrm_ppsc_wh += sr.pmic_slave_w as f64 * loss_share * dt_h;
                            c.rail_5v_io_wh += rail_5v_io_w as f64 * dt_h;
                            if sr.ssd_rail_w > 0.0 {
                                c.ssd_smc_wh += sr.ssd_rail_w as f64 * dt_h;
                                c.ssd_bank0_wh += sr.ssd_bank0_w as f64 * dt_h;
                                c.ssd_bank1_wh += sr.ssd_bank1_w as f64 * dt_h;
                            }
                            if let Some(kw) = sr.keyboard_rail_w {
                                c.keyboard_smc_wh += kw as f64 * dt_h;
                            }
                            if let Some(aw) = sr.audio_rail_w {
                                c.audio_smc_wh += aw as f64 * dt_h;
                            }
                        }
                        mg.sys_power_w = eff_sys;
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
        {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let mut power_sma = crate::sma::TimeSma::new(300.0);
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

                    if let Ok(mg) = m.lock() {
                        if b.present && !b.external_connected && mg.sys_power_w > 0.0 {
                            b.drain_w = mg.sys_power_w as f64;
                        }
                    }
                    if b.present {
                        power_sma.push(b.drain_w.abs() as f32);
                    }
                    if b.present && b.time_remaining_min <= 0 && b.capacity_wh > 0.0 {
                        let avg_power = power_sma.get() as f64;
                        if avg_power > 0.5 {
                            let remaining_wh = b.capacity_wh * b.percent / 100.0;
                            b.time_remaining_min = if b.external_connected {
                                let full_wh = b.capacity_wh - remaining_wh;
                                (full_wh / avg_power * 60.0) as i64
                            } else {
                                (remaining_wh / avg_power * 60.0) as i64
                            };
                        }
                    }

                    if let Ok(mut mg) = m.lock() {
                        if dt_h > 0.0 && b.present {
                            mg.cumulative.battery_net_wh += b.drain_w * dt_h;
                            if b.external_connected && b.drain_w < 0.0 {
                                mg.cumulative.battery_charged_wh += (-b.drain_w) * dt_h;
                            } else if !b.external_connected && b.drain_w > 0.0 {
                                mg.cumulative.battery_drained_wh += b.drain_w * dt_h;
                            }
                        }
                        mg.battery = b;
                        mg.adapter = adapter;
                        mg.usb_power_out_w = usb_ports.iter().fold(0.0, |w, p| w + p.power_w);
                        mg.usb_power_per_port = usb_ports;
                    }
                    if !stop.wait(dt) {
                        break;
                    }
                }
            }));
        }

        // ── Display brightness + class/refresh/ProMotion ─────────────────
        {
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
                    let display_id = unsafe { CGMainDisplayID() };
                    let (pixel_size, diag_inches) = match cached_geom {
                        Some((id, px, diag)) if id == display_id && px != (0, 0) => (px, diag),
                        _ => {
                            let px = read_display_native_pixel_size().unwrap_or_default();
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
                            mg.display.estimated_power_w =
                                if let Some((cur_ua, max_ua)) = backlight_current {
                                    if max_ua > 0 {
                                        let frac = cur_ua as f32 / max_ua as f32;
                                        let real_ma = frac * cal_max_ma;
                                        real_ma / 1000.0 * BACKLIGHT_VOLTAGE_V
                                    } else {
                                        br * MAX_DISPLAY_W
                                    }
                                } else {
                                    br * MAX_DISPLAY_W
                                };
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
        {
            let m = shared.clone();
            let mut kbd_reader = KeyboardBrightnessReader::default();
            let mut last_at: Option<Instant> = None;
            spawn_periodic(&mut handles, &stop, dt, move || {
                let now = Instant::now();
                let dt_h = last_at
                    .map(|t| now.duration_since(t).as_secs_f64() / 3600.0)
                    .unwrap_or(0.0);
                last_at = Some(now);
                if let Some(kbd_level) = kbd_reader.read() {
                    let est_w = kbd_level * MAX_KEYBOARD_W;
                    if let Ok(mut mg) = m.lock() {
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
        {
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
                    mg.audio = audio;
                    if let Some(sa) = sleep_asserts {
                        mg.power_assertions = sa;
                    }
                }
            });
        }

        // ── Network counters ─────────────────────────────────────────────
        {
            let m = shared.clone();
            let stop = stop.clone();
            handles.push(std::thread::spawn(move || {
                let mut prev: Option<(Instant, io_counters::NetCounters)> = None;
                while stop.is_running() {
                    let cur = io_counters::read_net_counters();
                    let now = Instant::now();
                    if let Some((prev_time, ref prev_counters)) = prev {
                        let dt_s = now.duration_since(prev_time).as_secs_f64();
                        let (net_in, net_out) =
                            io_counters::compute_net_deltas(prev_counters, &cur);
                        let net = io_counters::compute_net_rates(prev_counters, &cur, dt_s);
                        let (eth_iface, wifi_iface) = m
                            .lock()
                            .map(|mg| {
                                (
                                    mg.ethernet.interface_name.clone(),
                                    mg.wifi.interface_name.clone(),
                                )
                            })
                            .unwrap_or_default();
                        let (eth_in, eth_out, eth_net) = if !eth_iface.is_empty() {
                            let (bi, bo) = io_counters::compute_net_deltas_iface(
                                prev_counters,
                                &cur,
                                &eth_iface,
                            );
                            let r = io_counters::compute_net_rates_iface(
                                prev_counters,
                                &cur,
                                dt_s,
                                &eth_iface,
                            );
                            (bi, bo, r)
                        } else {
                            (0, 0, Default::default())
                        };
                        let (wifi_in, wifi_out, wifi_net) = if !wifi_iface.is_empty() {
                            let (bi, bo) = io_counters::compute_net_deltas_iface(
                                prev_counters,
                                &cur,
                                &wifi_iface,
                            );
                            let r = io_counters::compute_net_rates_iface(
                                prev_counters,
                                &cur,
                                dt_s,
                                &wifi_iface,
                            );
                            (bi, bo, r)
                        } else {
                            (0, 0, Default::default())
                        };
                        if let Ok(mut mg) = m.lock() {
                            mg.network = net;
                            mg.eth_network = eth_net;
                            mg.wifi_network = wifi_net;
                            mg.cumulative.net_down_bytes += net_in;
                            mg.cumulative.net_up_bytes += net_out;
                            mg.cumulative.eth_down_bytes += eth_in;
                            mg.cumulative.eth_up_bytes += eth_out;
                            mg.cumulative.wifi_down_bytes += wifi_in;
                            mg.cumulative.wifi_up_bytes += wifi_out;
                        }
                    }
                    prev = Some((now, cur));
                    if !stop.wait(dt) {
                        break;
                    }
                }
            }));
        }

        // ── USB enumeration (+ optional full power assertions) ───────────
        {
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
        {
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
        {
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
            {
                let slow_out = slow_proc_ctx.clone();
                let stop_slow = stop.clone();
                let slow_period = NET_COUNTERS_REFRESH.max(dt);
                handles.push(std::thread::spawn(move || {
                    let mut slow_iter = 0u64;
                    let mut cached_win = std::collections::HashMap::new();
                    while stop_slow.is_running() {
                        let fresh_snap = io_counters::read_proc_net_snapshot();
                        let fresh_stamp = Instant::now();
                        if slow_iter.is_multiple_of(2) {
                            cached_win = read_window_context_by_pid();
                        }
                        slow_iter = slow_iter.wrapping_add(1);
                        if let Ok(mut guard) = slow_out.lock() {
                            guard.net_snap = fresh_snap;
                            guard.net_read_at = Some(fresh_stamp);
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
                let dns = io_counters::DnsResolver::global();

                while stop.is_running() {
                    let (scan, unreadable) = scanner.scan();
                    let fast_pids = tracker.fast_socket_candidate_pids(&scan);
                    let fast_sockets =
                        io_counters::read_fast_sockets_for_pids(&fast_pids, Some(dns));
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

                    let report = tracker.update_full(
                        &scan,
                        &net_snap.totals,
                        ProcessHwContext {
                            gpu_clients: Some(&gpu_clients),
                            windows: Some(&win_ctx),
                            net_sockets: Some(&net_snap.sockets),
                            fast_sockets: Some(&fast_sockets),
                            net_stamp: net_read_at,
                            dns: Some(dns),
                            soc_cpu_w,
                            soc_gpu_w,
                            soc_dram_w,
                            ssd_w,
                            total_busy_cores,
                            mem_used_bytes,
                            unreadable_count: unreadable,
                        },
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
