//! S7 (`VICTORY_LS_COPYBACK=1`): Title copy-back hooks ported verbatim from
//! `Larp/larp-main` v1.2.0 (`apps/larp/src/copyback.rs` + `apps/larp/src/hooks.rs`
//! `readback_dest`).
//!
//! Replaces 7 title functions, retargets 1 direct call site (`query_read`),
//! detours `xmem_readback_item_alloc_dest_q` (`readback_dest` for `Case::Item`),
//! and (under `--features diagnostics`) detours 3 water CPU read points — 12
//! hooks total, zero collisions with S2/S3/S4/S10/S13.
//!
//! Strict no-op when `VICTORY_LS_COPYBACK=0` (unset). All-or-none prologue
//! verification before writing a single byte to the mapped title image.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use victory_core::larp_bus;
use victory_core::ls_copyback_hooks::{CopyBackHooks, HookFn};

/// Cross-crate callbacks wired by `apps/victory/src/run.rs` into `victory-gpu::copyback`.
#[derive(Clone, Copy)]
pub struct CopyBackCallbacks {
    /// `victory_hle::copyback::buffers::texture_buffer(resource, case_u8)`
    pub texture_buffer: fn(usize, u8) -> Result<usize, &'static str>,
    /// `victory_hle::copyback::buffers::card_written(resource)`
    pub card_written: fn(usize) -> bool,
    /// `victory_hle::copyback::buffers::item_block(resource, level, slice, pitch, size)`
    pub item_block: fn(usize, u32, u32, u32, u32) -> Result<usize, &'static str>,
    /// `victory_hle::copyback::buffers::item_copy(list, block)`
    pub item_copy: fn(usize, usize) -> bool,
    /// `victory_hle::copyback::buffers::item_free(block)`
    pub item_free: fn(usize) -> bool,
    /// Whether `VICTORY_LS_ENHANCED_BARRIERS=1` is requested/active (for §10 startup log).
    pub enhanced_barriers_requested: fn() -> bool,
    #[cfg(feature = "diagnostics")]
    pub read_buffer: fn(usize),
    #[cfg(feature = "diagnostics")]
    pub read_views: fn(usize),
    #[cfg(feature = "diagnostics")]
    pub read_water: fn(u8, &[usize], Option<bool>),
}

/// Installation outcome summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub active: bool,
    pub installed: usize,
    pub failed: usize,
}

/// The table of the build, where the image is, and the runtime callbacks.
struct At {
    c: CopyBackHooks,
    base: usize,
    cb: CopyBackCallbacks,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("ls_copyback: set before the hooks are placed")
}

/// Original `xmem_readback_item_alloc_dest_q` trampoline for non-`card_written`
/// textures (preserves stock `window_a`/`window_b` handling when S4 is off).
static ORIG_READBACK_DEST: AtomicUsize = AtomicUsize::new(0);

/// `Case` tags matching `victory_gpu::copyback::buffers::Case`.
const CASE_REGION_MAP: u8 = 0;
const CASE_QUERY_TARGET: u8 = 1;
const CASE_WATER_TARGET: u8 = 2;

/// Reads the current thread's title static TLS block (`gs:[0x58][title_tls_index]`).
#[inline]
unsafe fn title_tls_block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe {
        std::arch::asm!(
            "mov {}, gs:[0x58]",
            out(reg) array,
            options(nostack, readonly, preserves_flags)
        );
    }
    let index = crate::tls::title_tls_index().unwrap_or(0) as usize;
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + index * 8) as *const usize).read() }
}

/// A value of `T` at `at` (title memory, any alignment).
///
/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

/// # Safety
/// `at` is writable for `T`.
unsafe fn put<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// The layer could not give a texture or an item what the title reads:
/// said, then the process stops.
fn stop(what: &str, why: &str) -> ! {
    tracing::error!("copies back: {what}: {why}; stopping");
    std::process::abort()
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

impl At {
    fn f(&self, rva: usize) -> usize {
        self.base + rva
    }
    fn g(&self, rva: usize) -> usize {
        self.base + rva
    }
    /// # Safety
    /// `rva` is a title function of no argument.
    unsafe fn call0(&self, rva: usize) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn() -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f()
    }
    /// # Safety
    /// `rva` is a title function of this argument.
    unsafe fn call1(&self, rva: usize, a: u64) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a)
    }
    /// `d3dx_format_bits_per_element_q(format) -> bits`.
    fn bits(&self, format: u8) -> u32 {
        // SAFETY: the title's function of one argument.
        unsafe { self.call1(self.c.calls.bits_per_element, u64::from(format)) as u32 }
    }
    /// The calling thread's id as the title keeps it in its thread-local
    /// block (`+0x1438`, set when `+0x1440` is 1), made at the first ask as
    /// the title makes it: the flag set, then `sub_1400063F0` (the thread id).
    fn thread_id(&self) -> u64 {
        let g = &self.c.globals;
        // SAFETY: the thread's block of the title's and its fields; the
        // title's function of no argument.
        unsafe {
            let block = title_tls_block();
            if get::<u8>(block + g.tls_thread_id_set) != 1 {
                put::<u8>(block + g.tls_thread_id_set, 1);
                let id = self.call0(self.c.calls.thread_id);
                put::<u64>(block + g.tls_thread_id, id);
            }
            get::<u64>(block + g.tls_thread_id)
        }
    }
}

/// The readback buffer of the texture whose resource object is `resource`,
/// where the title asked `tex_cpu_address_of_q` for the texture's memory.
fn buffer_of(resource: usize, case: u8) -> u64 {
    match (at().cb.texture_buffer)(resource, case) {
        Ok(address) => address as u64,
        Err(why) => stop(&format!("no readback buffer for a texture the CPU reads by address (case={case})"), why),
    }
}

/// In place of `tex_rtgt_cpu_view_init_q(view, rtgt, _)` 0x141FE2E30.
extern "system" fn view_init(view: u64, rtgt: u64, _c: u64) -> u64 {
    let t = at();
    let (view, rtgt) = (view as usize, rtgt as usize);
    let id = t.thread_id();
    if rtgt == 0 || id == u64::MAX {
        return id;
    }
    // SAFETY: the title's view, rtgt and texture, as the title reads them.
    unsafe {
        let texture = get::<usize>(rtgt + 8);
        put::<u64>(view, rtgt as u64);
        put::<u32>(view + 0x10, t.bits(get::<u8>(texture + 0x3F)) >> 3);
        let level = (get::<u8>(rtgt + 0x12) >> 1) & 0xF;
        put::<u32>(view + 0x14, (u32::from(get::<u16>(texture + 0x38)) >> level).max(1));
        put::<u32>(view + 0x18, (u32::from(get::<u16>(texture + 0x3A)) >> level).max(1));
        let address = buffer_of(get::<usize>(texture + 0x20), CASE_REGION_MAP);
        put::<u64>(view + 8, address);
        address
    }
}

/// In place of `tex_water_query_cpu_views_setup_q(query, slots, a, b, c)` 0x144F41850.
extern "system" fn views_setup(query: u64, slots: u64, a: f32, b: f32, c: f32) -> u64 {
    let t = at();
    let (calls, g) = (&t.c.calls, &t.c.globals);
    let (query, slots) = (query as usize, slots as usize);
    // SAFETY: the title's functions of no argument, its globals, query and
    // slot views, as the title reads and writes them.
    unsafe {
        t.call0(calls.fill_watersystemheightmap);
        let first = get::<u64>(t.g(g.views[0])) != 0;
        t.call0(calls.fill_heightmap_bc7);
        let both = get::<u64>(t.g(g.views[1])) != 0 && first;
        t.call0(calls.fill_rgba8_256x128);
        put::<u32>(query + 0xC, 3);
        let mut ok = get::<u64>(t.g(g.views[2])) != 0 && both;
        let mut k = 0usize;
        loop {
            if !ok || get::<u32>(slots + 8 + 16 * k) == 0 {
                return 0;
            }
            let previous = get::<usize>(slots + 0x68 + 8 * k);
            let current = get::<usize>(slots + 0x50 + 8 * k);
            if current == 0 || previous == 0 {
                return 0;
            }
            let at = query + 32 * k;
            let texture = get::<usize>(get::<usize>(current + 0x10) + 8);
            if texture != 0 {
                put::<u64>(at + 0x28, get::<u64>(t.g(g.region_map_layout)));
                put::<u64>(at + 0x20, u64::from(get::<u16>(texture + 0x3A)) << 32 | u64::from(get::<u16>(texture + 0x38)));
                let mut address = get::<u64>(current + 0x18);
                if address == 0 {
                    address = buffer_of(get::<usize>(texture + 0x20), CASE_REGION_MAP);
                }
                put::<u64>(at + 0x18, address);
            }
            let texture = get::<usize>(get::<usize>(previous + 0x10) + 8);
            let address = if texture == 0 {
                get::<u64>(at + 0x78)
            } else {
                put::<u64>(at + 0x88, get::<u64>(t.g(g.region_map_layout)));
                put::<u64>(at + 0x80, u64::from(get::<u16>(texture + 0x3A)) << 32 | u64::from(get::<u16>(texture + 0x38)));
                let mut address = get::<u64>(previous + 0x18);
                if address == 0 {
                    address = buffer_of(get::<usize>(texture + 0x20), CASE_REGION_MAP);
                }
                put::<u64>(at + 0x78, address);
                address
            };
            ok = address != 0 && get::<u64>(at + 0x18) != 0;
            k += 1;
            if k >= get::<u32>(query + 0xC) as usize {
                break;
            }
        }
        if ok {
            put::<f32>(query + 4, a);
            put::<f32>(query + 8, b);
            put::<f32>(query, c);
            put::<u64>(query + 0xD0, t.g(g.query_sampler) as u64);
            put::<f32>(query + 0xD8, get::<f32>(t.g(g.query_scale)));
        }
        u64::from(ok)
    }
}

/// In place of `tex_water_uav_target_create_cpu_view_q(object, format, width, height, cpu)` 0x142913410.
extern "system" fn target_create(object: u64, format: u64, width: u64, height: u64, cpu: u64) -> u64 {
    let t = at();
    // SAFETY: the title's function of seven arguments.
    unsafe {
        let f: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 =
            std::mem::transmute(t.f(t.c.calls.uav_target_create));
        f(object, format, width, height, 0, cpu & 0xFF, 0);
    }
    let object = object as usize;
    // SAFETY: the title's object and its texture, as the title reads them.
    unsafe {
        if get::<u64>(object + 0x10) != 0 {
            return 0;
        }
        if t.thread_id() == u64::MAX {
            return 0;
        }
        let texture = get::<usize>(get::<usize>(object) + 8);
        put::<u64>(object + 0x10, buffer_of(get::<usize>(texture + 0x20), CASE_WATER_TARGET));
    }
    0
}

/// In place of `tex_water_targets_a_clear_cpu_q()` 0x145EBEA10: nothing
/// (readback buffers are zeroed until their first copy).
extern "system" fn targets_a_clear() -> u64 {
    0
}

/// In place of `tex_water_query_item_create(item, layout)` 0x1429260E0.
extern "system" fn query_item_create(item: u64, layout: u64) -> u64 {
    let t = at();
    let at_ptr = item as usize;
    // SAFETY: the title's item in its making; its functions of two and five arguments.
    unsafe {
        put::<u32>(at_ptr + 0x38, 0);
        put::<u32>(at_ptr + 0x30, 2);
        let buffer: extern "system" fn(u64, u64) -> u64 = std::mem::transmute(t.f(t.c.calls.query_item_buffer));
        buffer(item, layout);
        buffer(item + 0x18, layout);
        let create: extern "system" fn(u64, u64, u64, u64, u64) -> u64 =
            std::mem::transmute(t.f(t.c.calls.uav_target_create_square));
        create(item + 0x278, 0x32, 0x40, 0, 0);
        let texture = get::<usize>(get::<usize>(at_ptr + 0x278) + 8);
        put::<u64>(at_ptr + 0x288, texture as u64);
        buffer_of(get::<usize>(texture + 0x20), CASE_QUERY_TARGET);
        texture as u64
    }
}

/// In place of the call of `tex_cpu_address_of_q(memory, resource)` at
/// 0x141491356 in `tex_water_query_readback_step_q` (state 3).
extern "system" fn query_target(_memory: u64, resource: u64) -> u64 {
    let address = buffer_of(resource as usize, CASE_QUERY_TARGET);
    #[cfg(feature = "diagnostics")]
    (at().cb.read_buffer)(address as usize);
    address
}

/// In place of `gctx_copy_from_texture_memory_q(context, item)` 0x140979650.
extern "system" fn copy_from_texture(context: u64, item: u64) -> u64 {
    let t = at();
    let g = &t.c.globals;
    let (context, item) = (context as usize, item as usize);
    // SAFETY: the title's context, item and list, as the title reads them.
    unsafe {
        let destination = get::<u64>(item + 0x50);
        if destination == 0 {
            return 0;
        }
        let mut list = get::<usize>(context + g.context_list);
        if list == 0 {
            t.call1(t.c.calls.cmdlist_begin, (context + g.context_begin) as u64);
            list = get::<usize>(context + g.context_list);
        }
        if (t.cb.item_copy)(list, destination as usize) {
            return 0;
        }
        let size = u64::from(get::<u32>(item + 0x24));
        let source = t.call1(t.c.calls.gpu_address, get::<u64>(item + 0x30));
        let destination = get::<u64>(item + 0x50);
        let method: extern "system" fn(usize, u64, u64, u64, u32) -> u64 =
            std::mem::transmute(get::<usize>(get::<usize>(list) + 0x1F0));
        method(list, destination, source, size, 0);
    }
    0
}

/// In place of `tex_readback_item_free_copy_dest_q(item)` 0x141F79130.
extern "system" fn free_copy_dest(item: u64) -> u64 {
    let t = at();
    let item = item as usize;
    // SAFETY: the title's item; the title's function of one argument.
    unsafe {
        let destination = get::<u64>(item + 0x50);
        if destination != 0 {
            if !(t.cb.item_free)(destination as usize) {
                t.call1(t.c.calls.free, destination);
            }
            put::<u64>(item + 0x50, 0);
        }
    }
    0
}

/// Whether an item of a card-written texture was said.
static ITEM_SAID: AtomicBool = AtomicBool::new(false);

/// Allocates a layer readback block for an item over a card-written texture
/// (ported verbatim from `apps/larp/src/copyback.rs::item_block`).
unsafe fn item_block(item: usize, resource: usize, layout: usize) -> u64 {
    if layout == 0 {
        stop(
            "no block for a readback item of a texture the card writes",
            "the title made no layout for its description",
        );
    }
    // SAFETY: by the caller: the item's fields and the layout's methods.
    unsafe {
        let methods = get::<usize>(layout);
        let size: extern "system" fn(usize) -> u64 = std::mem::transmute(get::<usize>(methods + 56));
        let offset: extern "system" fn(usize, u32, u32, u32, u32) -> u64 =
            std::mem::transmute(get::<usize>(methods + 16));
        let pitch = get::<u32>(item + 0x58);
        let layout_size = size(layout) & 0xFFFF_FFFF;
        let row = offset(layout, 0, 1, 0, 0);
        if row != u64::from(pitch) {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    resource = format_args!("{resource:#x}"),
                    row,
                    pitch,
                    "copies back: a readback item's plain layout has rows {row} bytes apart, its pitch is {pitch}; \
                     its reader finds texels where the block does not hold them"
                );
            }
        }
        let level = get::<u32>(item + 0x40);
        let slice = get::<u32>(item + 0x44);
        let rows = u64::from(get::<u32>(item + 0x24));
        let want = layout_size.max(rows) as u32;
        let block = match (at().cb.item_block)(resource, level, slice, pitch, want) {
            Ok(block) => block as u64,
            Err(why) => stop("no block for a readback item of a texture the card writes", why),
        };
        put::<u64>(item + 0x50, block);
        put::<u64>(item + 0x18, block);
        put::<u32>(item + 0x24, layout_size as u32);
        if !ITEM_SAID.swap(true, Ordering::Relaxed) {
            tracing::debug!(
                "copies back: the first readback item of a texture the card writes: {}x{} format {:#x} level {level}, \
                 pitch {pitch}, {layout_size} bytes, in a block of the layer's",
                get::<u16>(item + 8),
                get::<u16>(item + 0xA),
                get::<u8>(item + 0xF),
            );
        }
        layout_size
    }
}

/// Handles `Case::Item` for a card-written texture inside
/// `xmem_readback_item_alloc_dest_q(item)` (`0x0097_99E0`). Returns `Some(size)`
/// if `item`'s texture is card-written (handled by S7), or `None` otherwise so
/// either S4's `readback_dest` or the original title function handles it.
fn try_readback_dest_card_written(item: *mut u8) -> Option<u64> {
    let t = at();
    if item.is_null() {
        return None;
    }
    // SAFETY: `item` is the title's `rage_tex_readback_item`.
    let texture = unsafe { item.add(0x30).cast::<*mut u8>().read_unaligned() };
    if texture.is_null() {
        return None;
    }
    let resource = unsafe { texture.add(0x20).cast::<usize>().read_unaligned() };
    if !(t.cb.card_written)(resource) {
        return None;
    }
    let calls = &t.c.readback_calls;
    // SAFETY: verified build RVAs and signatures from disassembly.
    unsafe {
        let substitute: extern "system" fn(u32) -> u32 = std::mem::transmute(t.f(calls.substitute));
        let blocks: extern "system" fn(u32, u32, u32) -> u32 = std::mem::transmute(t.f(calls.blocks));
        let bits: extern "system" fn(u32) -> u32 = std::mem::transmute(t.f(calls.bits));
        let getter: extern "system" fn(*mut u8) -> usize = std::mem::transmute(t.f(calls.getter));
        let set_getter: extern "system" fn(*mut u8, usize) = std::mem::transmute(t.f(calls.set_getter));

        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth = if item.add(0xE).read() == 3 {
            u32::from(item.add(0xC).cast::<u16>().read_unaligned())
        } else {
            1
        };
        item.add(0x24)
            .cast::<u32>()
            .write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);

        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        std::ptr::copy_nonoverlapping(item.add(8).cast_const(), b, 14);
        b.add(8).write(0);
        b.add(0xC).write(b.add(0xC).read() & !0x10);
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x18)
            .cast::<u32>()
            .write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        let layout = getter(b);
        set_getter(item, layout);
        Some(item_block(item as usize, resource, layout))
    }
}

/// Detour of `xmem_readback_item_alloc_dest_q(item)` (`0x0097_99E0`, hook #12).
///
/// For card-written textures, runs the exact v1.2.0 `readback_dest` block path
/// (`Case::Item`: format substitution, pitch/size calculation, plain layout
/// getter, `item_block`). For non-card-written textures, forwards untouched to
/// the original title function so stock window A/B behavior stays intact even
/// when S4 (`stream_pager`) is not enabled.
extern "system" fn detour_readback_dest(item: *mut u8) -> u64 {
    if let Some(size) = try_readback_dest_card_written(item) {
        return size;
    }
    // SAFETY: original `xmem_readback_item_alloc_dest_q` trampoline stored by `detour`.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_READBACK_DEST.load(Ordering::Acquire)) };
    original(item)
}

// ----- The check's read points (diagnostics) -----

#[cfg(feature = "diagnostics")]
static REGION_SAMPLE: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SET_B_SAMPLE: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SET_A_SAMPLE: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "diagnostics")]
extern "system" fn region_sampled(query: u64, out: u64, xy: u64, d: u64) -> u64 {
    (at().cb.read_views)(query as usize);
    // SAFETY: the function as it was; the fourth register is passed as found.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(REGION_SAMPLE.load(Ordering::Acquire)) };
    original(query, out, xy, d)
}

#[cfg(feature = "diagnostics")]
extern "system" fn set_b_sampled(kind: u64, cells: u64, count: u64, out: u64) -> u64 {
    let t = at();
    let b = &t.c.set_b;
    // SAFETY: the title's globals in its mapped image; the records' pointers are 8-byte fields.
    unsafe {
        let slot = (get::<u32>(t.g(b.slot)) as usize + 1) % 3;
        let (first, stride, records) = b.kinds[(kind as u32).min(2) as usize];
        for r in 0..records {
            let record = t.g(first) + slot * stride + r * b.record;
            let cpus = b.pointers.map(|p| get::<usize>(record + p));
            (t.cb.read_water)(1, &cpus, Some(get::<u32>(record + b.written) == 1));
        }
    }
    // SAFETY: the function as it was, which takes the four arguments.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(SET_B_SAMPLE.load(Ordering::Acquire)) };
    original(kind, cells, count, out)
}

#[cfg(feature = "diagnostics")]
extern "system" fn set_a_sampled(entry: u64, xy: u64, a: u64, b: u64) -> u64 {
    let pointers = at().c.set_a_pointers;
    if entry != 0 {
        let mut cpus = [0usize; 8];
        for (cpu, &p) in cpus.iter_mut().zip(pointers.iter()) {
            // SAFETY: the title's query entry, which the function reads.
            *cpu = unsafe { get::<usize>(entry as usize + p) };
        }
        (at().cb.read_water)(0, &cpus[..pointers.len().min(8)], None);
    }
    // SAFETY: as above.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(SET_A_SAMPLE.load(Ordering::Acquire)) };
    original(entry, xy, a, b)
}

/// Checks expected bytes at `base + rva` against `expected` without modifying memory.
/// Logs `tracing::error!` with expected vs found hex on any mismatch or bounds failure.
unsafe fn verify_bytes(base: usize, image_size: usize, name: &str, rva: usize, expected: &[u8]) -> Result<(), String> {
    if rva.checked_add(expected.len()).is_none_or(|end| end > image_size) {
        let msg = format!(
            "ls_copyback: {name} at title+{rva:#x} (len={}) is out of image bounds ({image_size:#x})",
            expected.len()
        );
        tracing::error!(rva = format_args!("{rva:#x}"), name, image_size, "{msg}");
        return Err(msg);
    }
    // SAFETY: bounds checked above against the mapped image.
    let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
    if found != expected {
        let exp_hex = hex_bytes(expected);
        let fnd_hex = hex_bytes(found);
        let msg = format!(
            "ls_copyback: prologue mismatch for {name} at title+{rva:#x}: expected [{exp_hex}], found [{fnd_hex}]"
        );
        tracing::error!(
            rva = format_args!("{rva:#x}"),
            name,
            expected = %exp_hex,
            found = %fnd_hex,
            "ls_copyback: prologue mismatch; leaving title unpatched (all-or-none)"
        );
        return Err(msg);
    }
    Ok(())
}

/// Verifies every required hook prologue/call-site against the mapped image
/// at `base` (size `image_size`) before any byte is written.
///
/// # Safety
/// `base..base + image_size` must be readable mapped image memory.
pub unsafe fn verify_all_prologues(table: &CopyBackHooks, base: usize, image_size: usize) -> Result<(), String> {
    let entries: [&HookFn; 8] = [
        &table.query_item_create,
        &table.view_init,
        &table.views_setup,
        &table.target_create,
        &table.targets_a_clear,
        &table.copy_from_texture,
        &table.free_copy_dest,
        &table.readback_dest,
    ];
    for f in entries {
        if f.rva == table.readback_dest.rva && crate::ls_streaming_hooks::is_rva_claimed(f.rva) {
            continue;
        }
        // SAFETY: forwarded from caller.
        unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry)? };
    }
    // SAFETY: forwarded from caller.
    unsafe { verify_bytes(base, image_size, table.query_read.name, table.query_read.rva, &table.query_read.bytes)? };
    Ok(())
}

/// Installs all S7 (`VICTORY_LS_COPYBACK=1`) hooks into the mapped title image
/// at `base` (size `image_size`). Strict no-op when `VICTORY_LS_COPYBACK=0`.
///
/// All-or-none: every required entry and the call site are verified before the
/// first patch is written. On mismatch, logs `error!` with RVA and expected vs
/// found hex and returns `Err` without modifying any byte.
///
/// # Safety
/// `base..base + image_size` must be the mapped title image before any title
/// thread starts executing.
pub unsafe fn install(
    table: Option<&'static CopyBackHooks>,
    base: usize,
    image_size: usize,
    callbacks: CopyBackCallbacks,
) -> Result<InstallReport, String> {
    if !larp_bus::ls_copyback_on() {
        return Ok(InstallReport::default());
    }
    let _ = larp_bus::check_copyback_legacy_conflicts_once();
    let Some(c) = table else {
        let msg = "ls_copyback: no S7 copyback hook table for this executable build".to_string();
        tracing::error!("{msg}");
        return Err(msg);
    };
    // All-or-none prologue verification before any write.
    // SAFETY: caller guarantees mapped image before title threads run.
    unsafe { verify_all_prologues(c, base, image_size)? };

    let _ = AT.set(At { c: *c, base, cb: callbacks });
    let mut report = InstallReport { active: true, installed: 0, failed: 0 };

    // 1. Call-site retarget: `tex_water_query_readback_step_q` -> `query_target`.
    let site = c.query_read;
    // SAFETY: verified above; direct call with matching signature; no title code runs yet.
    match unsafe { crate::detour::call_site(base + site.rva, &site.bytes, query_target as *const () as usize) } {
        Ok(()) => {
            report.installed += 1;
            tracing::info!(rva = format_args!("{:#x}", site.rva), name = site.name, "ls_copyback: call_site installed");
        }
        Err(e) => {
            let msg = format!("ls_copyback: call_site {} at title+{:#x} failed: {e}", site.name, site.rva);
            tracing::error!("{msg}");
            return Err(msg);
        }
    }

    // 2. Seven function replacements.
    let replacements: [(&HookFn, usize); 7] = [
        (&c.query_item_create, query_item_create as *const () as usize),
        (&c.view_init, view_init as *const () as usize),
        (&c.views_setup, views_setup as *const () as usize),
        (&c.target_create, target_create as *const () as usize),
        (&c.targets_a_clear, targets_a_clear as *const () as usize),
        (&c.copy_from_texture, copy_from_texture as *const () as usize),
        (&c.free_copy_dest, free_copy_dest as *const () as usize),
    ];
    for (f, hook) in replacements {
        // SAFETY: verified above; no title code runs yet.
        match unsafe { crate::detour::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => {
                report.installed += 1;
                tracing::info!(rva = format_args!("{:#x}", f.rva), name = f.name, "ls_copyback: replacement installed");
            }
            Err(e) => {
                let msg = format!("ls_copyback: replace {} at title+{:#x} failed: {e}", f.name, f.rva);
                tracing::error!("{msg}");
                return Err(msg);
            }
        }
    }

    // 3. Hook #12: `xmem_readback_item_alloc_dest_q` (Card-written -> Case::Item block).
    // When S4 (`ls_streaming_hooks`) already replaced `0x0097_99E0`, chain our
    // card-written handler into S4's `readback_dest` instead of double-hooking.
    let rd = &c.readback_dest;
    if crate::ls_streaming_hooks::is_rva_claimed(rd.rva) {
        crate::ls_streaming_hooks::register_readback_dest_cb(try_readback_dest_card_written);
        report.installed += 1;
        tracing::info!(
            rva = format_args!("{:#x}", rd.rva),
            name = rd.name,
            "ls_copyback: readback_dest owned by S4 pager; chained card-written callback (no double hook)"
        );
    } else {
        // SAFETY: verified above; no title code runs yet.
        match unsafe {
            crate::detour::detour(
                base + rd.rva,
                rd.entry,
                rd.rip_relative,
                detour_readback_dest as *const () as usize,
                &ORIG_READBACK_DEST,
            )
        } {
            Ok(()) => {
                report.installed += 1;
                tracing::info!(rva = format_args!("{:#x}", rd.rva), name = rd.name, "ls_copyback: detour installed");
            }
            Err(e) => {
                let msg = format!("ls_copyback: detour {} at title+{:#x} failed: {e}", rd.name, rd.rva);
                tracing::error!("{msg}");
                return Err(msg);
            }
        }
    }

    // 4. Diagnostics builds: 3 water CPU read-point detours (hooks #9, #10, #11).
    #[cfg(feature = "diagnostics")]
    {
        let detours = [
            (&c.region_sample, region_sampled as *const () as usize, &REGION_SAMPLE),
            (&c.set_b_sample, set_b_sampled as *const () as usize, &SET_B_SAMPLE),
            (&c.set_a_sample, set_a_sampled as *const () as usize, &SET_A_SAMPLE),
        ];
        for (f, hook, original) in detours {
            // SAFETY: verify bytes first so mismatch logs expected vs found hex cleanly.
            if unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) }.is_err() {
                report.failed += 1;
                continue;
            }
            match unsafe { crate::detour::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                Ok(()) => {
                    report.installed += 1;
                    tracing::info!(
                        rva = format_args!("{:#x}", f.rva),
                        name = f.name,
                        "ls_copyback: diagnostics read-point detour installed"
                    );
                }
                Err(e) => {
                    report.failed += 1;
                    tracing::error!(
                        rva = format_args!("{:#x}", f.rva),
                        name = f.name,
                        error = %e,
                        "ls_copyback: diagnostics read-point detour failed"
                    );
                }
            }
        }
    }

    if larp_bus::take_ls_copyback_startup_log() {
        let barrier_mode = if (callbacks.enhanced_barriers_requested)() {
            "enhanced (with legacy fallback if unsupported)"
        } else {
            "legacy ResourceBarrier fallback"
        };
        tracing::info!(
            hooks_installed = report.installed,
            hooks_failed = report.failed,
            barriers = barrier_mode,
            "VICTORY_LS_COPYBACK on: {} hooks installed, barriers={barrier_mode} (persistent readback buffers + range-tracked readback objects)",
            report.installed
        );
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use victory_core::ls_copyback_hooks::{
        CallSite, CopyBackCalls, CopyBackGlobals, ReadbackCalls, WaterSetB,
    };

    const TEST_TABLE: CopyBackHooks = CopyBackHooks {
        blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        view_init: HookFn {
            name: "tex_rtgt_cpu_view_init_q",
            rva: 0x01FE_2E30,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        views_setup: HookFn {
            name: "tex_water_query_cpu_views_setup_q",
            rva: 0x04F4_1850,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        target_create: HookFn {
            name: "tex_water_uav_target_create_cpu_view_q",
            rva: 0x0291_3410,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38],
            rip_relative: &[],
        },
        targets_a_clear: HookFn {
            name: "tex_water_targets_a_clear_cpu_q",
            rva: 0x05EB_EA10,
            entry: &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x63, 0x05, 0xBD, 0x57, 0x7F, 0x01],
            rip_relative: &[],
        },
        copy_from_texture: HookFn {
            name: "gctx_copy_from_texture_memory_q",
            rva: 0x0097_9650,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
            rip_relative: &[],
        },
        free_copy_dest: HookFn {
            name: "tex_readback_item_free_copy_dest_q",
            rva: 0x01F7_9130,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        query_item_create: HookFn {
            name: "tex_water_query_item_create",
            rva: 0x0292_60E0,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
            rip_relative: &[],
        },
        query_read: CallSite {
            name: "tex_water_query_readback_step_q(call tex_cpu_address_of_q)",
            rva: 0x0149_1356,
            bytes: [0xE8, 0xE5, 0x15, 0xB4, 0x03],
        },
        calls: CopyBackCalls {
            bits_per_element: 0x04D9_F3C0,
            thread_id: 0x0000_63F0,
            uav_target_create: 0x0291_34E0,
            uav_target_create_square: 0x0291_34B0,
            query_item_buffer: 0x01FB_66C0,
            fill_watersystemheightmap: 0x000B_4760,
            fill_heightmap_bc7: 0x000B_46E0,
            fill_rgba8_256x128: 0x000B_4670,
            gpu_address: 0x04EC_C8F0,
            cmdlist_begin: 0x0018_8430,
            free: 0x04D9_C130,
        },
        globals: CopyBackGlobals {
            region_map_layout: 0x07EC_8940,
            views: [0x07ED_03D0, 0x07EC_8950, 0x07ED_0410],
            query_sampler: 0x07EC_8678,
            query_scale: 0x0A91_D740,
            context_list: 0x0001_27C8,
            context_begin: 0x0001_2780,
            tls_thread_id: 0x1438,
            tls_thread_id_set: 0x1440,
        },
        region_sample: HookFn {
            name: "tex_water_region_map_sample_q",
            rva: 0x051D_CFF0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        set_b_sample: HookFn {
            name: "tex_water_set_b_sample_cpu",
            rva: 0x0004_7640,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        set_b: WaterSetB {
            slot: 0x07B9_9A38,
            kinds: [
                (0x07B9_96B0, 0x40, 1),
                (0x07B9_9770, 0x78, 2),
                (0x07B9_98D8, 0x40, 1),
            ],
            record: 0x38,
            pointers: [0x10, 0x28],
            written: 0x30,
        },
        set_a_sample: HookFn {
            name: "tex_water_query_sample_set_a_q",
            rva: 0x0124_E100,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        set_a_pointers: &[0x20, 0x38, 0x60, 0x78, 0xA0, 0xB8],
        readback_dest: HookFn {
            name: "xmem_readback_item_alloc_dest_q",
            rva: 0x0097_99E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        readback_calls: ReadbackCalls {
            substitute: 0x0248_4B20,
            blocks: 0x0515_1F10,
            bits: 0x04D9_F3C0,
            getter: 0x0097_9BC0,
            set_getter: 0x0019_C380,
            copy_wanted: 0x04F6_68F0,
            new16: 0x04F9_7130,
            plain_size: 0x0097_9820,
        },
    };

    #[test]
    fn ls_copyback_defaults_off_and_all_12_hooks_unique() {
        if std::env::var_os("VICTORY_LS_COPYBACK").is_none() {
            assert!(!larp_bus::ls_copyback_on());
        }
        let all = TEST_TABLE.all_rvas();
        assert_eq!(all.len(), 12);
        let mut seen = HashSet::new();
        for (name, rva) in all {
            assert!(seen.insert(rva), "duplicate RVA {rva:#x} for {name}");
        }
        // Check zero collisions with S13 (`ls_fixes`) RVAs.
        for rva in [0x00BC_0380usize, 0x0526_7747, 0x0200_E050, 0x0247_AD4A, 0x0247_A8B2] {
            assert!(!seen.contains(&rva), "S7 hook collides with S13 RVA {rva:#x}");
        }
        // Check prologue lengths fit detour::MAX_DISPLACED (5..=19).
        for f in [
            &TEST_TABLE.view_init,
            &TEST_TABLE.views_setup,
            &TEST_TABLE.target_create,
            &TEST_TABLE.targets_a_clear,
            &TEST_TABLE.copy_from_texture,
            &TEST_TABLE.free_copy_dest,
            &TEST_TABLE.query_item_create,
            &TEST_TABLE.region_sample,
            &TEST_TABLE.set_b_sample,
            &TEST_TABLE.set_a_sample,
            &TEST_TABLE.readback_dest,
        ] {
            assert!(
                (5..=19).contains(&f.entry.len()),
                "prologue len {} out of bounds for {}",
                f.entry.len(),
                f.name
            );
        }
        assert_eq!(TEST_TABLE.query_read.bytes[0], 0xE8);
    }

    #[test]
    fn ls_copyback_verify_prologues_rejects_mismatch_all_or_none() {
        // Synthetic compact table whose RVAs all lie inside a 4 KiB buffer.
        let mut table = TEST_TABLE;
        table.query_item_create.rva = 0x000;
        table.view_init.rva = 0x040;
        table.views_setup.rva = 0x080;
        table.target_create.rva = 0x0C0;
        table.targets_a_clear.rva = 0x100;
        table.copy_from_texture.rva = 0x140;
        table.free_copy_dest.rva = 0x180;
        table.readback_dest.rva = 0x1C0;
        table.query_read.rva = 0x200;

        let mut img = vec![0x90u8; 0x400];
        for f in [
            &table.query_item_create,
            &table.view_init,
            &table.views_setup,
            &table.target_create,
            &table.targets_a_clear,
            &table.copy_from_texture,
            &table.free_copy_dest,
            &table.readback_dest,
        ] {
            img[f.rva..f.rva + f.entry.len()].copy_from_slice(f.entry);
        }
        img[table.query_read.rva..table.query_read.rva + 5].copy_from_slice(&table.query_read.bytes);

        // Exact match succeeds.
        let ok = unsafe { verify_all_prologues(&table, img.as_ptr() as usize, img.len()) };
        assert!(ok.is_ok(), "expected exact match to pass, got {ok:?}");

        // Flip 1 byte in `query_read` -> fails with RVA and hex details, buffer untouched.
        img[table.query_read.rva + 2] ^= 0xFF;
        let snapshot = img.clone();
        let err = unsafe { verify_all_prologues(&table, img.as_ptr() as usize, img.len()) }
            .expect_err("expected mismatch error");
        assert!(err.contains("0x200"), "error should mention RVA: {err}");
        assert!(err.contains("expected ["), "error should mention expected bytes: {err}");
        assert!(err.contains("found ["), "error should mention found bytes: {err}");
        assert_eq!(img, snapshot, "all-or-none verification must never mutate memory");
    }
}
