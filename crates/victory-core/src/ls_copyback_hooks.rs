//! Shared data types for S7 (`VICTORY_LS_COPYBACK=1`) verified hook tables
//! passed from `victory-game` to `victory-loader`.

pub use crate::ls_buf_hooks::HookFn;

/// A five-byte direct `call rel32` (`E8 ...`) instruction in title code to
/// retarget at a single call site without detouring the callee globally.
#[derive(Clone, Copy, Debug)]
pub struct CallSite {
    pub name: &'static str,
    pub rva: usize,
    pub bytes: [u8; 5],
}

/// Title functions called by the S7 copyback replacements (not patched).
#[derive(Clone, Copy, Debug)]
pub struct CopyBackCalls {
    pub bits_per_element: usize,
    pub thread_id: usize,
    pub uav_target_create: usize,
    pub uav_target_create_square: usize,
    pub query_item_buffer: usize,
    pub fill_watersystemheightmap: usize,
    pub fill_heightmap_bc7: usize,
    pub fill_rgba8_256x128: usize,
    pub gpu_address: usize,
    pub cmdlist_begin: usize,
    pub free: usize,
}

/// Title globals and struct/TLS offsets read by the S7 copyback replacements.
#[derive(Clone, Copy, Debug)]
pub struct CopyBackGlobals {
    pub region_map_layout: usize,
    pub views: [usize; 3],
    pub query_sampler: usize,
    pub query_scale: usize,
    pub context_list: usize,
    pub context_begin: usize,
    pub tls_thread_id: usize,
    pub tls_thread_id_set: usize,
}

/// Title globals read by the diagnostics detour of `tex_water_set_b_sample_cpu`.
#[derive(Clone, Copy, Debug)]
pub struct WaterSetB {
    pub slot: usize,
    pub kinds: [(usize, usize, usize); 3],
    pub record: usize,
    pub pointers: [usize; 2],
    pub written: usize,
}

/// Title functions called by `readback_dest` (`xmem_readback_item_alloc_dest_q`).
#[derive(Clone, Copy, Debug)]
pub struct ReadbackCalls {
    pub substitute: usize,
    pub blocks: usize,
    pub bits: usize,
    pub getter: usize,
    pub set_getter: usize,
    pub copy_wanted: usize,
    pub new16: usize,
    pub plain_size: usize,
}

/// Complete S7 (`copyback`) per-build hook table: 7 replacements, 1 call-site
/// retarget, 3 diagnostics read-point detours, and `xmem_readback_item_alloc_dest_q`
/// (12 hooks total).
#[derive(Clone, Copy, Debug)]
pub struct CopyBackHooks {
    pub blake3: &'static str,
    pub view_init: HookFn,
    pub views_setup: HookFn,
    pub target_create: HookFn,
    pub targets_a_clear: HookFn,
    pub copy_from_texture: HookFn,
    pub free_copy_dest: HookFn,
    pub query_item_create: HookFn,
    pub query_read: CallSite,
    pub calls: CopyBackCalls,
    pub globals: CopyBackGlobals,
    pub region_sample: HookFn,
    pub set_b_sample: HookFn,
    pub set_b: WaterSetB,
    pub set_a_sample: HookFn,
    pub set_a_pointers: &'static [usize],
    pub readback_dest: HookFn,
    pub readback_calls: ReadbackCalls,
}

impl CopyBackHooks {
    /// Returns all 12 `(name, rva)` pairs in canonical installation order.
    pub const fn all_rvas(&self) -> [(&'static str, usize); 12] {
        [
            (self.query_item_create.name, self.query_item_create.rva),
            (self.view_init.name, self.view_init.rva),
            (self.views_setup.name, self.views_setup.rva),
            (self.target_create.name, self.target_create.rva),
            (self.targets_a_clear.name, self.targets_a_clear.rva),
            (self.copy_from_texture.name, self.copy_from_texture.rva),
            (self.free_copy_dest.name, self.free_copy_dest.rva),
            (self.query_read.name, self.query_read.rva),
            (self.readback_dest.name, self.readback_dest.rva),
            (self.region_sample.name, self.region_sample.rva),
            (self.set_b_sample.name, self.set_b_sample.rva),
            (self.set_a_sample.name, self.set_a_sample.rva),
        ]
    }
}
