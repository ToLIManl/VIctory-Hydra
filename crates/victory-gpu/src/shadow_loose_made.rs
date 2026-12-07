//! Windows of title memory outside buffers (`shadow::LOOSE`) made beside
//! the table's writer lock (`VICTORY_LOOSE_MADE_ASIDE=1`; off by default),
//! and how long that lock is held for writing (with `VICTORY_LOCK_STATS=1`).
//!
//! Why: a window not in the table was made under `LOOSE`'s writer lock: a
//! buffer created in card memory the CPU maps (or a CPU side and a card
//! side), then made resident, and its mapping into the card's address space
//! waited for. Every thread that looks up any window stood at the lock that
//! long.
//!
//! With the switch, the thread that misses claims the window's key under
//! the writer lock, lets the lock go, makes the window, takes the lock again
//! and puts it in. Another thread that asks for the same key meanwhile
//! waits for that window alone; lookups of every other window go on.
//!
//! **Hydra Safety Guard**: BOTH `port::place_for` AND `inplace::place_for`
//! stay strictly under `LOOSE.write()` so `shadow::in_place_let_go` can
//! never miss a placed window during a title-memory remap. Only
//! `window_mapped_for`, `window_card_for` + `CardCpu::Private`/shared
//! allocation, and plain shared-buffer fallback run aside from `LOOSE.write()`.

use std::sync::atomic::{AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::{
    Arena, Card, CardCpu, Shadow, WINDOW_CARD_BYTES, card_late, carded, host, window_card_for,
    window_mapped_for, windows_own,
};

/// `VICTORY_LOOSE_MADE_ASIDE=1`: windows made beside `LOOSE`'s writer lock
/// (off by default; read once).
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_LOOSE_MADE_ASIDE");
        if on {
            tracing::info!("windows of title memory made beside the windows' writer lock (VICTORY_LOOSE_MADE_ASIDE=1)");
        }
        on
    })
}

/// `VICTORY_LOCK_STATS=1`: records `LOOSE.write()` hold histograms by site.
fn lock_stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_LOCK_STATS"))
}

/// Keys of windows being made beside the lock, and the thread's wake-up for
/// those waiting for one.
static MAKING: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static MADE: Condvar = Condvar::new();

/// A key claimed ([`claim`]): let go (and the waiters woken) when dropped.
pub(super) struct Claim((u64, u64));

impl Drop for Claim {
    fn drop(&mut self) {
        let mut making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = making.iter().position(|&k| k == self.0) {
            making.swap_remove(i);
        }
        drop(making);
        MADE.notify_all();
    }
}

/// Under `LOOSE`'s writer lock: `key` claimed for this thread to make, for
/// an ask of `[address, end)`; or the key of a window another thread is
/// making that is this one or holds the whole ask (once it is in, the
/// ask's lookup may well pick it, as it would have under the lock before:
/// no second window over the same bytes made for nothing).
pub(super) fn claim(key: (u64, u64), address: u64, end: u64) -> Result<Claim, (u64, u64)> {
    let mut making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&other) = making.iter().find(|&&k| k == key || (k.0 <= address && k.0.saturating_add(k.1) >= end)) {
        return Err(other);
    }
    making.push(key);
    Ok(Claim(key))
}

/// Waits (without `LOOSE`'s lock) until no thread makes `key` any more.
pub(super) fn wait_for(key: (u64, u64)) {
    let began = std::time::Instant::now();
    let mut making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    while making.contains(&key) {
        making = MADE.wait(making).unwrap_or_else(|e| e.into_inner());
    }
    drop(making);
    STATS[3].fetch_add(1, Relaxed);
    STATS[4].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

/// Result of attempting the GPU/VRAM/CPU-mirror window allocation aside from
/// `LOOSE.write()`.
pub(super) enum MadeAside {
    /// A mapped-card or VRAM+CPU-mirror window was constructed aside from the lock.
    Ready(Arc<Shadow>),
    /// Neither mapped-card nor local VRAM card buffer was allocated; the caller
    /// must re-acquire `LOOSE.write()` and try `inplace::place_for` under the lock
    /// before falling back to [`make_shared_aside`].
    NeedInplaceOrShared,
    /// Allocation failed after taking a VRAM card buffer (e.g., private mirror OOM).
    Failed,
}

/// Attempts `window_mapped_for` and `window_card_for` + `CardCpu::Private`/shared
/// allocation aside from `LOOSE.write()`. Never calls `port::place_for` or
/// `inplace::place_for` (both stay strictly under `LOOSE.write()`).
pub(super) fn make_aside(start: u64, len: u64) -> MadeAside {
    // One buffer in the card's memory, filled by the CPU through the bus.
    if let Some((buffer, data)) = window_mapped_for(len) {
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} mapped on the card"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        shadow.window = true;
        shadow.mapped = true;
        return MadeAside::Ready(Arc::new(shadow));
    }
    // Prefer fast local VRAM (`window_card_for`) BEFORE `inplace`.
    let card_side: fn(u64) -> Option<ID3D12Resource> =
        |len| if card_late() > 0 && !windows_own() { None } else { window_card_for(len) };
    let Some(vram_gpu) = card_side(len) else {
        return MadeAside::NeedInplaceOrShared;
    };
    let (data, staging) = if CardCpu::private_enabled() {
        if let Some((cpu, data)) = CardCpu::allocate_mode(len, true) {
            (data, cpu)
        } else {
            WINDOW_CARD_BYTES.fetch_sub(len, Ordering::Relaxed);
            return MadeAside::Failed;
        }
    } else if let Some((shared, data)) = host().and_then(|h| h.shared_buffer(len)) {
        (data, CardCpu::Shared(shared))
    } else {
        WINDOW_CARD_BYTES.fetch_sub(len, Ordering::Relaxed);
        return MadeAside::Failed;
    };
    crate::host::name(&vram_gpu, || format!("title memory {start:#x}+{len:#x} on the card"));
    if let Some(cpu) = staging.shared() {
        crate::host::name(cpu, || format!("title memory {start:#x}+{len:#x}"));
    }
    let card = Card {
        staging,
        before: std::sync::OnceLock::new(),
        before_lock: Mutex::new(()),
        dirty: Mutex::default(),
        sent: Mutex::default(),
        touched: Default::default(),
        me: std::sync::OnceLock::new(),
        size: len,
        arena: Arena::No,
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { vram_gpu.GetGPUVirtualAddress() };
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        "loose memory copied to the host"
    );
    let mut shadow = Shadow::new(vram_gpu, data, gpu, start, len);
    shadow.window = true;
    shadow.card = Some(card);
    let shadow = Arc::new(shadow);
    carded(&shadow);
    MadeAside::Ready(shadow)
}

/// Plain shared-buffer fallback allocated aside from `LOOSE.write()` after
/// `inplace::place_for` returned `None` under `LOOSE.write()`.
pub(super) fn make_shared_aside(start: u64, len: u64) -> Option<Arc<Shadow>> {
    let (shared, data) = host()?.shared_buffer(len)?;
    crate::host::name(&shared, || format!("title memory {start:#x}+{len:#x}"));
    // SAFETY: a live buffer.
    let gpu = unsafe { shared.GetGPUVirtualAddress() };
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        "loose memory copied to the host"
    );
    let mut shadow = Shadow::new(shared, data, gpu, start, len);
    shadow.window = true;
    Some(Arc::new(shadow))
}

/// Since the last line: windows made; nanoseconds making them; of those,
/// made beside the lock; claims waited for and their nanoseconds; makings
/// that gave nothing; windows made beside the lock and retired unused.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// A window was made in `ns` (`aside`: beside the lock), or not (`None`).
pub(super) fn made(ns: u64, aside: bool, ok: bool) {
    if ok {
        STATS[0].fetch_add(1, Relaxed);
        STATS[1].fetch_add(ns, Relaxed);
        if aside {
            STATS[2].fetch_add(1, Relaxed);
        }
    } else {
        STATS[5].fetch_add(1, Relaxed);
    }
}

/// A window made beside the lock was not wanted after all.
pub(super) fn unwanted(shadow: Arc<Shadow>) {
    STATS[6].fetch_add(1, Relaxed);
    crate::host::retire(shadow);
}

/// The sections that hold `LOOSE` for writing, for the holds' histogram.
#[derive(Clone, Copy)]
pub(super) enum Site {
    /// `shadow::loose`: a window looked for and made under the lock (with
    /// the switch: looked for, or one made beside put in).
    Made = 0,
    /// The sweep's letting go of idle windows (`let_go_idle`).
    Sweep = 1,
    /// Title memory in place taken out (`in_place_let_go`).
    InPlace = 2,
}

const SITES: usize = 3;
const SITE_NAMES: [&str; SITES] = ["lookups that missed", "sweep", "in place let go"];
/// Upper bounds of the histogram's buckets, in nanoseconds (the last is
/// everything longer).
const BUCKETS: [u64; 4] = [10_000, 100_000, 1_000_000, 10_000_000];

/// Per site: holds, nanoseconds held, the longest, then the buckets.
static HOLDS: [[AtomicU64; 3 + BUCKETS.len() + 1]; SITES] = [const { [const { AtomicU64::new(0) }; 3 + BUCKETS.len() + 1] }; SITES];

/// A hold of `LOOSE` for writing being timed (only with `VICTORY_LOCK_STATS=1`).
pub(super) struct Hold(Option<(Site, std::time::Instant)>);

impl Hold {
    /// Right after the writer lock was taken.
    pub(super) fn new(site: Site) -> Hold {
        Hold(lock_stats_on().then(|| (site, std::time::Instant::now())))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some((site, began)) = self.0.take() {
            hold(site, began.elapsed().as_nanos() as u64);
        }
    }
}

fn hold(site: Site, ns: u64) {
    let h = &HOLDS[site as usize];
    h[0].fetch_add(1, Relaxed);
    h[1].fetch_add(ns, Relaxed);
    h[2].fetch_max(ns, Relaxed);
    let bucket = BUCKETS.iter().position(|&b| ns < b).unwrap_or(BUCKETS.len());
    h[3 + bucket].fetch_add(1, Relaxed);
}

/// The histogram's text for one site's counts, taken: `None` if no hold.
fn site_text(name: &str, c: &[u64], frames: f64) -> Option<String> {
    (c[0] > 0).then(|| {
        format!(
            "{name}: {:.1} holds, {:.0} us, longest {:.0} us [<10us {:.1}, <100us {:.1}, <1ms {:.1}, <10ms {:.1}, more {:.1}]",
            c[0] as f64 / frames,
            c[1] as f64 / 1000.0 / frames,
            c[2] as f64 / 1000.0,
            c[3] as f64 / frames,
            c[4] as f64 / frames,
            c[5] as f64 / frames,
            c[6] as f64 / frames,
            c[7] as f64 / frames
        )
    })
}

/// With the frame line (the switch or `VICTORY_LOCK_STATS=1`): windows made per
/// frame and how long, the waits for one another thread made, and with lock
/// stats the writer's holds by site.
pub(crate) fn line(frames: f64) {
    if frames <= 0.0 || !(on() || lock_stats_on()) {
        return;
    }
    let s = STATS.each_ref().map(|n| n.swap(0, Relaxed));
    let holds: Vec<String> = HOLDS
        .iter()
        .zip(SITE_NAMES)
        .filter_map(|(h, name)| {
            let c: Vec<u64> = h.iter().map(|n| n.swap(0, Relaxed)).collect();
            site_text(name, &c, frames)
        })
        .collect();
    if s.iter().all(|&n| n == 0) && holds.is_empty() {
        return;
    }
    tracing::info!(
        "windows of title memory made per frame (VICTORY_LOOSE_MADE_ASIDE={}): {:.2} made, {:.2} ms making them ({:.2} of them beside the writer lock), {:.2} waits for one another thread was making ({:.2} ms), {:.2} makings gave none, {:.2} made beside and retired unused; LOOSE held for writing (VICTORY_LOCK_STATS): {}",
        u8::from(on()),
        s[0] as f64 / frames,
        s[1] as f64 / 1e6 / frames,
        s[2] as f64 / frames,
        s[3] as f64 / frames,
        s[4] as f64 / 1e6 / frames,
        s[5] as f64 / frames,
        s[6] as f64 / frames,
        if holds.is_empty() { "-".to_string() } else { holds.join("; ") }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claimed_key_is_claimed_once_and_waited_for_until_let_go() {
        let key = (0x7777_0000_0000, 1 << 20);
        let first = claim(key, key.0, key.0 + 16).ok().expect("free");
        assert_eq!(claim(key, key.0, key.0 + 16).err(), Some(key));
        // Another key whose ask the window being made holds: waits for it.
        assert_eq!(claim((key.0 + 4096, 4096), key.0 + 4096, key.0 + 8192).err(), Some(key));
        // Another key, an ask the window does not hold: made beside.
        assert!(claim((key.0 + key.1, key.1), key.0 + key.1, key.0 + key.1 + 16).is_ok());
        assert!(claim((key.0 + 4096, key.1), key.0 + 4096, key.0 + key.1 + 1).is_ok());
        let waiter = std::thread::spawn(move || {
            wait_for(key);
            claim(key, key.0, key.0 + 16).is_ok()
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!waiter.is_finished());
        drop(first);
        assert!(waiter.join().unwrap());
        assert!(claim(key, key.0, key.0 + 16).is_ok());
    }

    #[test]
    fn holds_fall_in_their_buckets() {
        let c0: Vec<u64> = HOLDS[Site::InPlace as usize].iter().map(|n| n.swap(0, Relaxed)).collect();
        drop(c0);
        hold(Site::InPlace, 5_000);
        hold(Site::InPlace, 2_000_000);
        hold(Site::InPlace, 20_000_000);
        let c: Vec<u64> = HOLDS[Site::InPlace as usize].iter().map(|n| n.swap(0, Relaxed)).collect();
        assert_eq!(c[0], 3);
        assert_eq!(c[2], 20_000_000);
        assert_eq!(&c[3..], &[1, 0, 0, 1, 1]);
        assert!(site_text("x", &c, 1.0).unwrap().contains("longest 20000 us"));
    }
}
