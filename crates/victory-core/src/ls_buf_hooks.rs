//! Pure schema types for S2 (`finals` / `wcheap` / `bufobj` / `wcdemand` / `rootsize`)
//! title hooks and data structures.
//!
//! Shared between `victory-game` (per-build verified RVAs & prologues),
//! `victory-loader` (`ls_buf_hooks` runtime detour installer & unified
//! dispatchers), and `apps/victory` (wiring to `victory-hle` / `victory-gpu`),
//! without introducing circular crate dependencies.

/// Expanded write-combined heap size (3.75 GiB, 2 MiB-aligned max for the
/// title allocator's 32-bit offsets), patched when `VICTORY_LS_WCDEMAND=1`.
pub const WC_HEAP_EXPANDED: u64 = 0xF000_0000;

/// A verified title function prologue for `victory_loader::detour`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookFn {
    pub name: &'static str,
    pub rva: usize,
    pub entry: &'static [u8],
    pub rip_relative: &'static [usize],
}

/// Diagnostics-only watched write-combined rings (`gbuf_ring_lock_write`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchedRings {
    pub rings: &'static [usize],
    pub thread_flags: usize,
    pub thread_mask: u8,
    pub live_counter: usize,
    pub snapshot_counter: usize,
}

/// All per-build S2 hook sites and globals for one exact executable.
#[derive(Debug, Clone, Copy)]
pub struct S2Hooks {
    pub blake3: &'static str,
    /// `gbuf_create_resource(buf, init) -> bool` (shared RVA `0x0006_DC20`).
    pub gbuf_create_resource: HookFn,
    /// `gbuf_release(buffer)` (shared RVA `0x04FA_FDB0`).
    pub gbuf_release: HookFn,
    /// `gbuf_release_parts(parts)` (`0x04FA_FE10`).
    pub gbuf_release_parts: HookFn,
    /// `gbuf_ring_fill(ring, flags, factory) -> bool` (`0x0249_59D0`).
    pub gbuf_ring_fill: HookFn,
    /// `tex_lock(lock) -> bool` (shared RVA `0x0512_1690`).
    pub tex_lock: HookFn,
    /// `tex_unlock(lock)` (shared RVA `0x04E8_ABE0`).
    pub tex_unlock: HookFn,
    /// Four functions that make rings whose members are GPU-taken.
    pub taken_rings: [HookFn; 4],
    /// Function that makes rings whose members are `bufobj` CPU-written objects.
    pub object_rings: [HookFn; 1],
    /// `gbuf_ring_lock_write(ring, lock) -> bool` (diagnostics only).
    pub gbuf_ring_lock_write: HookFn,
    pub watched_rings: WatchedRings,
    /// `gctx_set_root_srv(ctx, addr, size) -> size` (`0x04F8_0240`).
    pub gctx_set_root_srv: HookFn,
    /// `cctx_set_root_srv(ctx, addr, size) -> size` (`0x0248_FF90`).
    pub cctx_set_root_srv: HookFn,
    /// Global pointer/object RVA of the title's write-combined heap allocator (`0x071C_2808`).
    pub wc_heap_allocator: usize,
    /// `xmem_extheap_alloc_vfn(allocator, size, align) -> ptr` (`0x0221_A620`).
    pub wc_heap_alloc: HookFn,
    /// `xmem_extheap_free_vfn(allocator, ptr)` (`0x053E_A000`).
    pub wc_heap_free: HookFn,
    /// Two 8-byte console WC heap size constants patched to [`WC_HEAP_EXPANDED`]
    /// when `VICTORY_LS_WCDEMAND=1`: `(rva, expected_console_bytes)`.
    pub wc_heap_sizes: [(usize, u64); 2],
}

/// Snapshot of a `rage_gpu_buffer` header read on the title thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S2Resource {
    pub mem_flags: u16,
    pub bind: u16,
    pub memory: usize,
    pub len: usize,
}

/// Snapshot of a `rage_tex_lock` record read on the title thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S2Lock {
    pub ptr: usize,
    pub size: usize,
    pub mode: u8,
    pub resource: Option<S2Resource>,
}

/// Diagnostics-only watched-ring metadata passed to `wcheap::watch_rings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S2RingWatch {
    pub tls_index: Option<u32>,
    pub flags_at: usize,
    pub flags_mask: u8,
    pub live_counter: usize,
    pub snapshot_counter: usize,
}
