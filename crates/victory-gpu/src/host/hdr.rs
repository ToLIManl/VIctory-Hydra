//! HDR presentation (`VICTORY_WD1_HDR=1`, default OFF): the display's
//! luminance for the title's `XDisplayTryEnableHdrMode`, and the swap chain's
//! colour space from the colour space of the scene plane the title presents.

#![allow(dead_code)]

use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use super::host;

/// Whether WD1 HDR presentation is opted in (`VICTORY_WD1_HDR=1`, default OFF).
#[inline]
pub(crate) fn hdr_enabled() -> bool {
    crate::asked_for!("VICTORY_WD1_HDR")
}

/// The swap chain shows an HDR colour space (PQ or scRGB).
static HDR_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

/// The colour space of the title's last PresentX plane (`u32::MAX`: none
/// given). Frame generation's own presents show the same.
static PLANE_COLOR_SPACE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

pub(crate) fn set_plane_color_space(color_space: Option<u32>) {
    PLANE_COLOR_SPACE.store(color_space.unwrap_or(u32::MAX), Ordering::Relaxed);
}

/// How bright SDR content (the game's interface, F1/F3 text) is shown on an
/// HDR output, in nits (`VICTORY_HDR_PAPER_WHITE`, 80 to 500, default 150).
pub(crate) fn paper_white() -> f32 {
    static NITS: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *NITS.get_or_init(|| {
        std::env::var("VICTORY_HDR_PAPER_WHITE")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(150.0)
            .clamp(80.0, 500.0)
    })
}

/// SMPTE ST 2084's constants, written as the standard writes them.
pub(crate) const PQ_M1: f64 = 2610.0 / 16384.0;
pub(crate) const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
pub(crate) const PQ_C1: f64 = 3424.0 / 4096.0;
pub(crate) const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
pub(crate) const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// Linear BT.709 to linear BT.2020, rows applied to a column (r, g, b).
pub(crate) const P709_TO_P2020: [[f64; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

/// SMPTE ST 2084 inverse EOTF: nits (0 to 10000) to the 0 to 1 PQ signal.
pub(crate) fn pq_encode(nits: f64) -> f64 {
    let y = if nits.is_finite() { nits.clamp(0.0, 10000.0) / 10000.0 } else { 0.0 };
    let p = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p)).powf(PQ_M2)
}

/// An SDR colour (8-bit, gamma 2.2, BT.709) as an R10G10B10A2 word on an
/// HDR10 output: BT.2020 in PQ, its white at `white` nits.
pub(crate) fn pq_word([r, g, b]: [u8; 3], white: f32) -> u32 {
    let lin = [r, g, b].map(|c| (f64::from(c) / 255.0).powf(2.2));
    let code = |row: &[f64; 3]| {
        let l = row[0] * lin[0] + row[1] * lin[1] + row[2] * lin[2];
        (pq_encode(l * f64::from(white)) * 1023.0).round() as u32
    };
    let [cr, cg, cb] = P709_TO_P2020.each_ref().map(code);
    cr | cg << 10 | cb << 20 | 3 << 30
}

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// `VICTORY_WD1_HDR=1` and the display is in HDR (`IDXGIOutput6::GetDesc1`),
/// with fallbacks and an optional `VICTORY_HDR_MAX_NITS` override.
pub fn hdr_display_info() -> Option<[f32; 3]> {
    static INFO: std::sync::OnceLock<Option<[f32; 3]>> = std::sync::OnceLock::new();
    *INFO.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = output_desc(false) else {
            tracing::warn!("HDR: the display could not be asked about HDR; the game renders SDR");
            return None;
        };
        tracing::info!(
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: the display is not in HDR (turn on HDR in Windows for it); the game renders SDR"
            );
            return None;
        }
        let override_max = std::env::var("VICTORY_HDR_MAX_NITS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|n| n.clamp(200.0, 10_000.0));
        let min = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() { d.MinLuminance } else { 0.001 };
        let mut max = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() { d.MaxLuminance } else { 1000.0 };
        let mut max_full = if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite() {
            d.MaxFullFrameLuminance
        } else {
            max
        };
        if let Some(n) = override_max {
            max = n;
            max_full = max_full.min(n);
        }
        Some([min, max, max_full])
    })
}

/// The first output's DXGI description: of the card we run on, or via a fresh
/// DXGI factory when `fresh_factory` is true or before `host()` exists.
fn output_desc(fresh_factory: bool) -> Option<DXGI_OUTPUT_DESC1> {
    // SAFETY: DXGI calls on interfaces we own.
    unsafe {
        let output: IDXGIOutput = match (!fresh_factory).then(host).flatten().and_then(|h| h.adapter.as_ref()) {
            Some(adapter) => adapter.EnumOutputs(0).ok()?,
            None => {
                let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
                factory.EnumAdapters1(0).ok()?.EnumOutputs(0).ok()?
            }
        };
        output.cast::<IDXGIOutput6>().ok()?.GetDesc1().ok()
    }
}

/// What the display can do and does about HDR, for the F1 menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DisplayHdr {
    /// Windows HDR is on for it; its peak in nits.
    On(u32),
    /// It can do HDR, but HDR is off in Windows.
    Off,
    /// It cannot do HDR.
    Unable,
    /// Windows did not say.
    Unknown,
}

/// Live display HDR status queried via a fresh DXGI factory at most once every
/// 2 seconds.
pub(crate) fn display_hdr() -> DisplayHdr {
    static LAST: std::sync::Mutex<Option<(std::time::Instant, DisplayHdr)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, state)) = *last
        && at.elapsed() < std::time::Duration::from_secs(2)
    {
        return state;
    }
    let state = ask_display_hdr();
    *last = Some((std::time::Instant::now(), state));
    state
}

fn ask_display_hdr() -> DisplayHdr {
    let Some(desc) = output_desc(true) else {
        return DisplayHdr::Unknown;
    };
    if desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
        DisplayHdr::On(desc.MaxLuminance.max(0.0).round() as u32)
    } else if desc.MaxLuminance > 300.0 && desc.MaxLuminance.is_finite() {
        DisplayHdr::Off
    } else {
        DisplayHdr::Unable
    }
}

/// Pure colour-space selection given whether HDR display info is active.
fn select_color_space(
    hdr_ready: bool,
    format: DXGI_FORMAT,
    plane_color_space: Option<u32>,
) -> DXGI_COLOR_SPACE_TYPE {
    if !hdr_ready {
        return DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    }
    if plane_color_space == Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32)
        || (format == DXGI_FORMAT_R10G10B10A2_UNORM && plane_color_space != Some(0))
    {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else if plane_color_space == Some(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709.0 as u32)
        || (format == DXGI_FORMAT_R16G16B16A16_FLOAT && plane_color_space != Some(0))
    {
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    }
}

/// The colour space for a swap chain of `format` showing a plane in
/// `plane_color_space`: HDR10 (PQ, BT.2020) or scRGB only with
/// `VICTORY_WD1_HDR=1` on a display in HDR.
fn target_color_space(format: DXGI_FORMAT, plane_color_space: Option<u32>) -> DXGI_COLOR_SPACE_TYPE {
    if hdr_display_info().is_none() {
        return DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    }
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    let key = ((format.0 as u64) << 32) | u64::from(plane_color_space.unwrap_or(u32::MAX));
    if LAST.swap(key, Ordering::Relaxed) != key {
        tracing::info!(format = format.0, plane_color_space = ?plane_color_space, "HDR present color space observation");
    }
    select_color_space(true, format, plane_color_space)
}

/// Drops the HDR state of a swap chain whose format changed.
pub(super) fn reset(color_space: &mut DXGI_COLOR_SPACE_TYPE) {
    *color_space = new_swap_chain();
}

/// The colour space a new swap chain is in (SDR), and no HDR shown until one
/// is set on it.
pub(super) fn new_swap_chain() -> DXGI_COLOR_SPACE_TYPE {
    HDR_ACTIVE.store(false, Ordering::Relaxed);
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
}

/// Sets the colour space of `swap_chain` (of `format`, now in `color_space`)
/// for the scene plane last presented, when it differs.
pub(super) fn show_color_space(
    swap_chain: &IDXGISwapChain3,
    color_space: &mut DXGI_COLOR_SPACE_TYPE,
    format: DXGI_FORMAT,
    frame: u64,
) {
    let plane_color_space = Some(PLANE_COLOR_SPACE.load(Ordering::Relaxed)).filter(|&c| c != u32::MAX);
    let want = target_color_space(format, plane_color_space);
    if *color_space == want {
        return;
    }
    // SAFETY: our live swap chain.
    let support = unsafe { swap_chain.CheckColorSpaceSupport(want) }.unwrap_or(0);
    // SAFETY: as above.
    match unsafe { swap_chain.SetColorSpace1(want) } {
        Ok(()) => {
            HDR_ACTIVE.store(
                want == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                    || want == DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
                Ordering::Relaxed,
            );
            tracing::info!(color_space = want.0, format = format.0, support, frame, "swap chain color space set");
        }
        Err(e) => {
            static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    error = %e,
                    color_space = want.0,
                    format = format.0,
                    support,
                    frame,
                    "swap chain color space not set (asked again each present, said once)"
                );
            }
            return;
        }
    }
    *color_space = want;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_off_keeps_sdr_color_space_and_no_display_info() {
        if !hdr_enabled() {
            assert_eq!(hdr_display_info(), None);
            assert_eq!(
                target_color_space(DXGI_FORMAT_R10G10B10A2_UNORM, Some(12)),
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            );
        }
        assert_eq!(
            select_color_space(false, DXGI_FORMAT_R10G10B10A2_UNORM, Some(12)),
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        );
        assert_eq!(
            select_color_space(true, DXGI_FORMAT_R10G10B10A2_UNORM, Some(12)),
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        );
        assert_eq!(
            select_color_space(true, DXGI_FORMAT_R16G16B16A16_FLOAT, None),
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        );
    }

    #[test]
    fn pq_ends_and_order() {
        assert!(pq_encode(0.0) < 1e-5);
        assert!((pq_encode(10000.0) - 1.0).abs() < 1e-9);
        let mut last = -1.0;
        for n in [0.0, 0.1, 1.0, 80.0, 203.0, 1000.0, 4000.0, 10000.0] {
            let v = pq_encode(n);
            assert!(v > last);
            last = v;
        }
        assert_eq!(pq_encode(f64::NAN), pq_encode(0.0));
        assert_eq!(pq_encode(20000.0), pq_encode(10000.0));
    }

    #[test]
    fn pq_matches_st_2084() {
        for (nits, code) in [
            (80.0, 497),
            (100.0, 520),
            (203.0, 594),
            (400.0, 668),
            (1000.0, 769),
            (10000.0, 1023),
        ] {
            assert_eq!((pq_encode(nits) * 1023.0).round() as u32, code, "{nits} nits");
        }
        assert!((pq_encode(100.0) - 0.508078).abs() < 2e-6);
        assert!((pq_encode(1000.0) - 0.751827).abs() < 2e-6);
    }

    #[test]
    fn text_white_is_paper_white_and_black_is_black() {
        let white = pq_word([255, 255, 255], 203.0);
        assert_eq!(white >> 30, 3);
        for channel in [white & 1023, (white >> 10) & 1023, (white >> 20) & 1023] {
            assert_eq!(channel, 594);
        }
        assert_eq!(pq_word([0, 0, 0], 203.0), 3 << 30);
    }

    const XY_709: [[f64; 2]; 3] = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]];
    const XY_2020: [[f64; 2]; 3] = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];
    const XY_D65: [f64; 2] = [0.3127, 0.3290];

    type M3 = [[f64; 3]; 3];

    fn mul(a: &M3, b: &M3) -> M3 {
        std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
    }

    fn inverse(m: &M3) -> M3 {
        let [[a, b, c], [d, e, f], [g, h, i]] = *m;
        let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
        [
            [(e * i - f * h) / det, (c * h - b * i) / det, (b * f - c * e) / det],
            [(f * g - d * i) / det, (a * i - c * g) / det, (c * d - a * f) / det],
            [(d * h - e * g) / det, (b * g - a * h) / det, (a * e - b * d) / det],
        ]
    }

    fn to_xyz(primaries: &[[f64; 2]; 3]) -> M3 {
        let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
        let columns = primaries.map(xyz);
        let unscaled: M3 = std::array::from_fn(|r| std::array::from_fn(|c| columns[c][r]));
        let white = xyz(XY_D65);
        let inv = inverse(&unscaled);
        let scale: [f64; 3] = std::array::from_fn(|r| (0..3).map(|c| inv[r][c] * white[c]).sum());
        std::array::from_fn(|r| std::array::from_fn(|c| unscaled[r][c] * scale[c]))
    }

    #[test]
    fn the_gamut_matrix_follows_from_the_primaries() {
        let up = mul(&inverse(&to_xyz(&XY_2020)), &to_xyz(&XY_709));
        for r in 0..3 {
            for c in 0..3 {
                assert!((up[r][c] - P709_TO_P2020[r][c]).abs() < 5e-7, "[{r}][{c}]");
            }
            assert!((P709_TO_P2020[r].iter().sum::<f64>() - 1.0).abs() < 1e-6, "white stays white");
        }
    }
}
