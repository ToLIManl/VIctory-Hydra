//! Screenshots the title asks for (`XAppCaptureTakeScreenshot`, in
//! `victory_hle`): the next frame the host presents is copied into a
//! read-back buffer on its present list, which then runs at once, and its
//! rows are saved as a PNG at the path asked for, on a thread of their own.
//!
//! Also what the diagnostics captures (`capture`) read frames back and
//! write PNG files with.
//!
//! shortcut: the frame after the call, not the one on screen at the call
//! (a flip-model back buffer holds nothing once presented); the title's
//! next frame is what it drew for the photo, give or take its interface.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static AHEAD: Mutex<Vec<(u64, PathBuf, ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>> =
    Mutex::new(Vec::new());

/// Asks for the next presented frame to be saved as a PNG at `path`.
pub fn request(path: PathBuf) {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(path);
}

/// Periodic zero-stall screenshot directory (`VICTORY_SHOTS_DIR`) and interval
/// (`VICTORY_SHOTS_EVERY_MS`, default 2000 ms; off by default when unset).
fn shots_schedule() -> Option<&'static (PathBuf, Duration, Instant)> {
    static SCHED: OnceLock<Option<(PathBuf, Duration, Instant)>> = OnceLock::new();
    SCHED
        .get_or_init(|| {
            let dir = PathBuf::from(std::env::var_os("VICTORY_SHOTS_DIR")?);
            if dir.as_os_str().is_empty() {
                return None;
            }
            let probe = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if probe.ancestors().any(|a| a.join(".victory-root").exists()) {
                tracing::warn!(path = %dir.display(), "VICTORY_SHOTS_DIR refused (inside repository)");
                return None;
            }
            let every_ms = std::env::var("VICTORY_SHOTS_EVERY_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(2000)
                .clamp(250, 60_000);
            tracing::info!(dir = %dir.display(), every_ms, "periodic non-blocking SwapChain screenshots enabled");
            Some((dir, Duration::from_millis(every_ms), Instant::now()))
        })
        .as_ref()
}

/// Whether periodic screenshots (`VICTORY_SHOTS_DIR`) save half-resolution JPEGs
/// on a bounded persistent worker (`VICTORY_SHOTS_HALF_JPEG=1`, default `0` = OFF).
fn half_jpeg_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHOTS_HALF_JPEG").is_some_and(|v| v == "1"))
}

fn local_hhmmss() -> (u16, u16, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    (st.wHour, st.wMinute, st.wSecond)
}

fn local_hhmmss_ms() -> (u16, u16, u16, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    (st.wHour, st.wMinute, st.wSecond, st.wMilliseconds)
}

static TRACE_EVENT_SHOT: Mutex<Option<PathBuf>> = Mutex::new(None);
static LAST_TRACE_SHOT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Queues a non-blocking SwapChain screenshot for `VICTORY_TRACE=1` events,
/// throttled to at most 1 screenshot every 500 ms. Returns the file basename if queued.
pub fn request_trace_event_shot(tracer: &str, frame: u64) -> Option<String> {
    let (dir, _, started) = shots_schedule()?;
    let now_ms = started.elapsed().as_millis() as u64 + 500;
    let prev = LAST_TRACE_SHOT_MS.load(std::sync::atomic::Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 500 {
        return None;
    }
    if LAST_TRACE_SHOT_MS
        .compare_exchange(
            prev,
            now_ms,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return None;
    }
    let (hh, mm, ss, mmm) = local_hhmmss_ms();
    let ext = if half_jpeg_on() { "jpg" } else { "png" };
    let name = format!("trace_{hh:02}{mm:02}{ss:02}_{mmm:03}_f{frame}_{tracer}.{ext}");
    let full = dir.join(&name);
    *TRACE_EVENT_SHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(full);
    Some(name)
}

/// Returns a periodic screenshot path when due (`<HHMMSS>_<fps>fps_<cause>.jpg`
/// when `VICTORY_SHOTS_HALF_JPEG=1`, else `t{sec:04}_f{frame}.png`), without
/// forcing synchronous GPU readback on `Present`.
pub(crate) fn due_ahead(frame: u64) -> Option<PathBuf> {
    if let Some(ev_path) = TRACE_EVENT_SHOT.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Some(ev_path);
    }
    let (dir, every, started) = shots_schedule()?;
    static LAST_DUE: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    let mut last = LAST_DUE.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|prev| now.duration_since(prev) < *every) {
        return None;
    }
    *last = Some(now);
    if half_jpeg_on() {
        let (hh, mm, ss) = local_hhmmss();
        let (fps, cause) = crate::host::diag_log::last_fps_and_cause();
        let base = format!("{hh:02}{mm:02}{ss:02}_{fps:.1}fps_{cause}.jpg");
        let candidate = dir.join(&base);
        if !candidate.exists() {
            return Some(candidate);
        }
        return Some(dir.join(format!("{hh:02}{mm:02}{ss:02}_f{frame}_{fps:.1}fps_{cause}.jpg")));
    }
    let sec = now.duration_since(*started).as_secs();
    Some(dir.join(format!("t{sec:04}_f{frame}.png")))
}

pub(crate) fn queue_ahead(
    flown: u64,
    path: PathBuf,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    if flown == 0 {
        save(path, &buffer, &footprint);
        return;
    }
    AHEAD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((flown, path, buffer, footprint));
}

pub(crate) fn drain_ahead(finished: u64) {
    if shots_schedule().is_none() {
        return;
    }
    let ready: Vec<_> = {
        let mut q = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::new();
        let mut i = 0;
        while i < q.len() {
            if q[i].0 <= finished {
                ready.push(q.remove(i));
            } else {
                i += 1;
            }
        }
        ready
    };
    for (_, path, buffer, footprint) in ready {
        if half_jpeg_on() {
            save_half_jpeg_async(path, buffer, footprint);
        } else {
            save(path, &buffer, &footprint);
        }
    }
}

type JpegJob = (PathBuf, ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT);

/// Enqueues a completed readback buffer onto the single persistent JPEG worker
/// (`sync_channel(2)`): zero presenter-thread `Map`/`memcpy`, zero unbounded threads.
fn save_half_jpeg_async(
    path: PathBuf,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    static TX: OnceLock<std::sync::mpsc::SyncSender<JpegJob>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<JpegJob>(2);
        let _ = std::thread::Builder::new()
            .name("victory-shot-jpeg".into())
            .spawn(move || {
                let mut rgb_buf = Vec::new();
                while let Ok((path, buffer, footprint)) = rx.recv() {
                    let f = footprint.Footprint;
                    let (w, h, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
                    let Some(kind) = Kind::of(f.Format) else {
                        continue;
                    };
                    if w < 2 || h < 2 {
                        continue;
                    }
                    let (w2, h2) = (w / 2, h / 2);
                    let mapped_ok = unsafe {
                        let mut data = std::ptr::null_mut();
                        if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                            let slice = std::slice::from_raw_parts(data.cast::<u8>(), pitch * h);
                            downsample_2x2_rgb(kind, w, h, pitch, slice, &mut rgb_buf);
                            buffer.Unmap(0, None);
                            true
                        } else {
                            false
                        }
                    };
                    drop(buffer);
                    if !mapped_ok {
                        continue;
                    }
                    let jpg = encode_jpeg_rgb(w2 as u32, h2 as u32, &rgb_buf, 82);
                    let _ = path
                        .parent()
                        .map_or(Ok(()), std::fs::create_dir_all)
                        .and_then(|()| std::fs::write(&path, jpg));
                }
            });
        tx
    });
    let _ = tx.try_send((path, buffer, footprint));
}

/// Where the frame being presented now is to be saved, if a screenshot is
/// asked for (one per frame).
pub(crate) fn take() -> Option<PathBuf> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    (!pending.is_empty()).then(|| pending.remove(0))
}

/// Records a copy of subresource `sub` of `texture` (in the copy-source
/// state) into a new read-back buffer on `list`: the buffer and the rows'
/// footprint.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a live texture; outputs for one subresource.
    unsafe {
        let desc = texture.GetDesc();
        device.GetCopyableFootprints(
            &desc,
            sub,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        Some((buffer, footprint))
    }
}

/// Saves the frame read back into `buffer` (its copy has run) as an RGB PNG
/// at `path`: the rows are copied out here, encoded and written on a thread
/// of their own. 8-bit RGBA and BGRA, and 10-bit RGB, frames; others are
/// logged and not saved.
pub(crate) fn save(
    path: PathBuf,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let f = footprint.Footprint;
    let (width, height, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let Some(kind) = Kind::of(f.Format) else {
        tracing::warn!(
            format = f.Format.0,
            "screenshot not saved: the frame is not 8- or 10-bit colour"
        );
        return;
    };
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy has run (the present list was waited for); the
    // mapping spans the footprint's rows.
    let rows = unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            tracing::warn!("screenshot not saved: the read-back buffer did not map");
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * height).to_vec();
        buffer.Unmap(0, None);
        rows
    };
    std::thread::spawn(move || {
        let png = encode_png(
            width as u32,
            height as u32,
            &filtered_rgb(kind, width, height, pitch, &rows),
        );
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, png));
        match written {
            Ok(()) => tracing::info!(path = %path.display(), width, height, "screenshot saved"),
            Err(e) => tracing::warn!(error = %e, path = %path.display(), "screenshot not saved"),
        }
    });
}

/// The pixel layouts [`save`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Rgba8,
    Bgra8,
    Rgb10A2,
}

impl Kind {
    fn of(format: DXGI_FORMAT) -> Option<Kind> {
        Some(match format {
            DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => Kind::Rgba8,
            DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Kind::Bgra8,
            DXGI_FORMAT_R10G10B10A2_UNORM => Kind::Rgb10A2,
            _ => return None,
        })
    }
}

/// PNG scanlines of 8-bit RGB (filter byte 0, then the pixels) from rows of
/// four-byte pixels `pitch` bytes apart.
fn filtered_rgb(kind: Kind, width: usize, height: usize, pitch: usize, rows: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 3 + 1) * height);
    for y in 0..height {
        raw.push(0);
        for p in rows[y * pitch..][..width * 4].chunks_exact(4) {
            match kind {
                Kind::Rgba8 => raw.extend_from_slice(&p[..3]),
                Kind::Bgra8 => raw.extend([p[2], p[1], p[0]]),
                Kind::Rgb10A2 => {
                    let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                    raw.extend([0, 10, 20].map(|shift| ((v >> shift & 0x3ff) >> 2) as u8));
                }
            }
        }
    }
    raw
}

/// A PNG of `w * h` pixels of 8-bit RGB from its scanlines `raw` (each row
/// behind its filter byte).
pub(crate) fn encode_png(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(w.to_be_bytes());
    header.extend(h.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, rc) = zlib_rs::compress_slice(&mut compressed, raw, zlib_rs::DeflateConfig::new(3));
    debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[inline]
fn decode_px_rgb(kind: Kind, p: &[u8]) -> [u32; 3] {
    match kind {
        Kind::Rgba8 => [u32::from(p[0]), u32::from(p[1]), u32::from(p[2])],
        Kind::Bgra8 => [u32::from(p[2]), u32::from(p[1]), u32::from(p[0])],
        Kind::Rgb10A2 => {
            let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            [
                (v & 0x3ff) >> 2,
                ((v >> 10) & 0x3ff) >> 2,
                ((v >> 20) & 0x3ff) >> 2,
            ]
        }
    }
}

/// 2x2 box-filter downsample from `(width, height)` `rows` into `(width/2, height/2)` RGB24.
fn downsample_2x2_rgb(
    kind: Kind,
    width: usize,
    height: usize,
    pitch: usize,
    rows: &[u8],
    out: &mut Vec<u8>,
) {
    let (w2, h2) = (width / 2, height / 2);
    out.clear();
    out.reserve(w2 * h2 * 3);
    for y2 in 0..h2 {
        let r0 = &rows[(y2 * 2) * pitch..][..(w2 * 2) * 4];
        let r1 = &rows[(y2 * 2 + 1) * pitch..][..(w2 * 2) * 4];
        for x2 in 0..w2 {
            let off = x2 * 8;
            let a = decode_px_rgb(kind, &r0[off..off + 4]);
            let b = decode_px_rgb(kind, &r0[off + 4..off + 8]);
            let c = decode_px_rgb(kind, &r1[off..off + 4]);
            let d = decode_px_rgb(kind, &r1[off + 4..off + 8]);
            out.push(((a[0] + b[0] + c[0] + d[0] + 2) >> 2) as u8);
            out.push(((a[1] + b[1] + c[1] + d[1] + 2) >> 2) as u8);
            out.push(((a[2] + b[2] + c[2] + d[2] + 2) >> 2) as u8);
        }
    }
}

/// Baseline sequential YCbCr 4:4:4 JPEG encoder (ITU-T T.81 Annex K tables).
pub(crate) fn encode_jpeg_rgb(width: u32, height: u32, rgb: &[u8], quality: u8) -> Vec<u8> {
    const ZIGZAG: [usize; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
        20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
        58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
    ];
    const STD_Y_QT: [u8; 64] = [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69,
        56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81,
        104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ];
    const STD_C_QT: [u8; 64] = [
        17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99,
        99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    ];
    const DC_Y_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
    const DC_Y_VAL: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const DC_C_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
    const DC_C_VAL: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const AC_Y_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
    const AC_Y_VAL: [u8; 162] = [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61,
        0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52,
        0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25,
        0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45,
        0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64,
        0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83,
        0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
        0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
        0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3,
        0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8,
        0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ];
    const AC_C_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
    const AC_C_VAL: [u8; 162] = [
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61,
        0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33,
        0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18,
        0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44,
        0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63,
        0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a,
        0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97,
        0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4,
        0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
        0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7,
        0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ];

    fn build_huff(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
        let mut table = [(0u16, 0u8); 256];
        let mut code = 0u16;
        let mut k = 0usize;
        for (i, &cnt) in bits.iter().enumerate() {
            let len = (i + 1) as u8;
            for _ in 0..cnt {
                table[vals[k] as usize] = (code, len);
                code = code.wrapping_add(1);
                k += 1;
            }
            code <<= 1;
        }
        table
    }

    fn fdct_1d(s: &mut [f32; 8]) {
        let s07 = s[0] + s[7];
        let s16 = s[1] + s[6];
        let s25 = s[2] + s[5];
        let s34 = s[3] + s[4];
        let t0 = s07 + s34;
        let t3 = s07 - s34;
        let t1 = s16 + s25;
        let t2 = s16 - s25;
        let d07 = s[0] - s[7];
        let d16 = s[1] - s[6];
        let d25 = s[2] - s[5];
        let d34 = s[3] - s[4];
        s[0] = t0 + t1;
        s[4] = t0 - t1;
        let z1 = (t2 + t3) * std::f32::consts::FRAC_1_SQRT_2;
        s[2] = t3 + z1;
        s[6] = t3 - z1;
        let u0 = d34 + d25;
        let u1 = d25 + d16;
        let u2 = d16 + d07;
        let z5 = (u0 - u2) * 0.382_683_43;
        let z2 = 0.541_196_1 * u0 + z5;
        let z4 = 1.306_563 * u2 + z5;
        let z3 = u1 * std::f32::consts::FRAC_1_SQRT_2;
        let z11 = d07 + z3;
        let z13 = d07 - z3;
        s[5] = z13 + z2;
        s[3] = z13 - z2;
        s[1] = z11 + z4;
        s[7] = z11 - z4;
    }

    const AAN_SCALE: [f32; 8] = [
        1.0,
        1.387_039_8,
        1.306_563,
        1.175_875_5,
        1.0,
        0.785_694_96,
        0.541_196_1,
        0.275_899_38,
    ];

    let q = u32::from(quality.clamp(1, 100));
    let scale_pct = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut y_qt_nat = [0u8; 64];
    let mut c_qt_nat = [0u8; 64];
    for i in 0..64 {
        y_qt_nat[i] = ((u32::from(STD_Y_QT[i]) * scale_pct + 50) / 100).clamp(1, 255) as u8;
        c_qt_nat[i] = ((u32::from(STD_C_QT[i]) * scale_pct + 50) / 100).clamp(1, 255) as u8;
    }
    let mut y_qt_zz = [0u8; 64];
    let mut c_qt_zz = [0u8; 64];
    let mut y_inv = [0.0f32; 64];
    let mut c_inv = [0.0f32; 64];
    for (zz, &nat) in ZIGZAG.iter().enumerate() {
        y_qt_zz[zz] = y_qt_nat[nat];
        c_qt_zz[zz] = c_qt_nat[nat];
        let s = AAN_SCALE[nat / 8] * AAN_SCALE[nat % 8] * 8.0;
        y_inv[zz] = 1.0 / (f32::from(y_qt_zz[zz]) * s);
        c_inv[zz] = 1.0 / (f32::from(c_qt_zz[zz]) * s);
    }

    let dc_y = build_huff(&DC_Y_BITS, &DC_Y_VAL);
    let dc_c = build_huff(&DC_C_BITS, &DC_C_VAL);
    let ac_y = build_huff(&AC_Y_BITS, &AC_Y_VAL);
    let ac_c = build_huff(&AC_C_BITS, &AC_C_VAL);

    let (w, h) = (width as usize, height as usize);
    let mut out = Vec::with_capacity((w * h) / 2 + 1024);
    // SOI + APP0 (JFIF 1.01)
    out.extend_from_slice(&[
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00,
    ]);
    // DQT 0 (Y) + DQT 1 (CbCr)
    out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x84, 0x00]);
    out.extend_from_slice(&y_qt_zz);
    out.push(0x01);
    out.extend_from_slice(&c_qt_zz);
    // SOF0 (Baseline DCT, 3 components, 4:4:4 sampling 0x11)
    out.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
    out.extend_from_slice(&(height as u16).to_be_bytes());
    out.extend_from_slice(&(width as u16).to_be_bytes());
    out.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    // DHT (4 tables combined)
    let dht_len: u16 = 2 + (1 + 16 + 12) * 2 + (1 + 16 + 162) * 2;
    out.extend_from_slice(&[0xff, 0xc4]);
    out.extend_from_slice(&dht_len.to_be_bytes());
    for (cls_id, bits, vals) in [
        (0x00u8, &DC_Y_BITS, &DC_Y_VAL[..]),
        (0x10u8, &AC_Y_BITS, &AC_Y_VAL[..]),
        (0x01u8, &DC_C_BITS, &DC_C_VAL[..]),
        (0x11u8, &AC_C_BITS, &AC_C_VAL[..]),
    ] {
        out.push(cls_id);
        out.extend_from_slice(bits);
        out.extend_from_slice(vals);
    }
    // SOS
    out.extend_from_slice(&[
        0xff, 0xda, 0x00, 0x0c, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00,
    ]);

    struct BitWriter {
        out: Vec<u8>,
        buf: u64,
        cnt: u8,
    }
    impl BitWriter {
        fn push(&mut self, code: u16, len: u8) {
            self.buf = (self.buf << len) | u64::from(code & ((1u32 << len) - 1) as u16);
            self.cnt += len;
            while self.cnt >= 8 {
                self.cnt -= 8;
                let byte = ((self.buf >> self.cnt) & 0xff) as u8;
                self.out.push(byte);
                if byte == 0xff {
                    self.out.push(0x00);
                }
            }
        }
        fn flush_ones(&mut self) {
            if self.cnt > 0 {
                let pad = 8 - self.cnt;
                self.push((1u16 << pad) - 1, pad);
            }
        }
    }

    let mut bw = BitWriter { out, buf: 0, cnt: 0 };

    let encode_block = |blk: &mut [f32; 64],
                        inv_q: &[f32; 64],
                        prev_dc: &mut i32,
                        dc_h: &[(u16, u8); 256],
                        ac_h: &[(u16, u8); 256],
                        bw: &mut BitWriter| {
        for row in 0..8 {
            let mut r = [
                blk[row * 8],
                blk[row * 8 + 1],
                blk[row * 8 + 2],
                blk[row * 8 + 3],
                blk[row * 8 + 4],
                blk[row * 8 + 5],
                blk[row * 8 + 6],
                blk[row * 8 + 7],
            ];
            fdct_1d(&mut r);
            blk[row * 8..row * 8 + 8].copy_from_slice(&r);
        }
        for col in 0..8 {
            let mut c = [
                blk[col],
                blk[8 + col],
                blk[16 + col],
                blk[24 + col],
                blk[32 + col],
                blk[40 + col],
                blk[48 + col],
                blk[56 + col],
            ];
            fdct_1d(&mut c);
            for k in 0..8 {
                blk[k * 8 + col] = c[k];
            }
        }
        let mut qz = [0i32; 64];
        qz[0] = (blk[0] * inv_q[0]).round().clamp(-2047.0, 2047.0) as i32;
        for zz in 1..64 {
            qz[zz] = (blk[ZIGZAG[zz]] * inv_q[zz]).round().clamp(-1023.0, 1023.0) as i32;
        }
        let diff = (qz[0] - *prev_dc).clamp(-2047, 2047);
        *prev_dc = qz[0];
        if diff == 0 {
            let (hc, hl) = dc_h[0];
            bw.push(hc, hl);
        } else {
            let abs = diff.unsigned_abs();
            let nbits = (32 - abs.leading_zeros()) as u8;
            let (hc, hl) = dc_h[nbits as usize];
            bw.push(hc, hl);
            let mag = if diff > 0 { diff as u16 } else { (diff - 1) as u16 };
            bw.push(mag, nbits);
        }
        let mut last_nz = 63usize;
        while last_nz > 0 && qz[last_nz] == 0 {
            last_nz -= 1;
        }
        let mut k = 1usize;
        while k <= last_nz {
            let mut zeros = 0usize;
            while qz[k] == 0 {
                zeros += 1;
                k += 1;
            }
            while zeros >= 16 {
                let (hc, hl) = ac_h[0xf0];
                bw.push(hc, hl);
                zeros -= 16;
            }
            let val = qz[k];
            let abs = val.unsigned_abs();
            let nbits = (32 - abs.leading_zeros()) as u8;
            let sym = ((zeros as u8) << 4) | nbits;
            let (hc, hl) = ac_h[sym as usize];
            bw.push(hc, hl);
            let mag = if val > 0 { val as u16 } else { (val - 1) as u16 };
            bw.push(mag, nbits);
            k += 1;
        }
        if last_nz < 63 {
            let (hc, hl) = ac_h[0x00];
            bw.push(hc, hl);
        }
    };

    let mut prev_y = 0i32;
    let mut prev_cb = 0i32;
    let mut prev_cr = 0i32;
    let mut by = [0.0f32; 64];
    let mut bcb = [0.0f32; 64];
    let mut bcr = [0.0f32; 64];

    let mcu_w = w.div_ceil(8);
    let mcu_h = h.div_ceil(8);
    for my in 0..mcu_h {
        for mx in 0..mcu_w {
            for dy in 0..8 {
                let py = (my * 8 + dy).min(h.saturating_sub(1));
                for dx in 0..8 {
                    let px = (mx * 8 + dx).min(w.saturating_sub(1));
                    let idx = (py * w + px) * 3;
                    let (r, g, b) = (
                        f32::from(rgb[idx]),
                        f32::from(rgb[idx + 1]),
                        f32::from(rgb[idx + 2]),
                    );
                    let p = dy * 8 + dx;
                    by[p] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    bcb[p] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                    bcr[p] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
                }
            }
            encode_block(&mut by, &y_inv, &mut prev_y, &dc_y, &ac_y, &mut bw);
            encode_block(&mut bcb, &c_inv, &mut prev_cb, &dc_c, &ac_c, &mut bw);
            encode_block(&mut bcr, &c_inv, &mut prev_cr, &dc_c, &ac_c, &mut bw);
        }
    }
    bw.flush_ones();
    bw.out.extend_from_slice(&[0xff, 0xd9]);
    bw.out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requests are served one per frame, in order.
    #[test]
    fn requests_are_taken_in_order_one_at_a_time() {
        // (Other tests do not ask for screenshots.)
        assert_eq!(take(), None);
        request(PathBuf::from("a.png"));
        request(PathBuf::from("b.png"));
        assert_eq!(take(), Some(PathBuf::from("a.png")));
        assert_eq!(take(), Some(PathBuf::from("b.png")));
        assert_eq!(take(), None);
    }

    /// Each layout comes out as RGB, rows past the width and pitch padding
    /// left out.
    #[test]
    fn pixels_become_rgb_scanlines() {
        let pitch = 12;
        let mut rows = vec![0xee; pitch * 2];
        rows[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        rows[pitch..pitch + 8].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(
            filtered_rgb(Kind::Rgba8, 2, 2, pitch, &rows),
            [0, 1, 2, 3, 5, 6, 7, 0, 9, 10, 11, 13, 14, 15]
        );
        assert_eq!(
            filtered_rgb(Kind::Bgra8, 2, 1, pitch, &rows),
            [0, 3, 2, 1, 7, 6, 5]
        );
        // 10-bit: red 0x3ff, green 0x200, blue 0.
        let v: u32 = 0x3ff | 0x200 << 10;
        assert_eq!(
            filtered_rgb(Kind::Rgb10A2, 1, 1, 4, &v.to_le_bytes()),
            [0, 255, 128, 0]
        );
        assert_eq!(Kind::of(DXGI_FORMAT_R16G16B16A16_FLOAT), None);
    }

    /// A PNG's structure: signature, IHDR of the size, a CRC that a
    /// standard CRC-32 check value confirms, and the trailer.
    #[test]
    fn png_files_have_their_structure() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b"IEND"), 0xae42_6082, "the PNG check value");
        let png = encode_png(2, 1, &[0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 1]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn half_downsample_and_jpeg_encoder_produce_valid_jfif_stream() {
        let mut src = Vec::with_capacity(16 * 16 * 4);
        for y in 0..16u8 {
            for x in 0..16u8 {
                src.extend_from_slice(&[x * 16, y * 16, 128, 255]);
            }
        }
        let mut half = Vec::new();
        downsample_2x2_rgb(Kind::Rgba8, 16, 16, 16 * 4, &src, &mut half);
        assert_eq!(half.len(), 8 * 8 * 3);
        let jpg = encode_jpeg_rgb(8, 8, &half, 85);
        assert_eq!(&jpg[..2], &[0xff, 0xd8], "SOI");
        assert_eq!(&jpg[jpg.len() - 2..], &[0xff, 0xd9], "EOI");
        assert!(jpg.windows(4).any(|w| w == [0xff, 0xc0, 0x00, 0x11]), "SOF0");
        let tmp = std::env::temp_dir().join("victory_test_half_diag.jpg");
        std::fs::write(&tmp, &jpg).unwrap();
    }
}
