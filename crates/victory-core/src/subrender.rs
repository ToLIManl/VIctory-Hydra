//! Pure schema types for larp Group 19 subrender recording threads (5 -> 6/7/8).
//!
//! Shared between `victory-game` (per-build tables and offsets) and
//! `victory-loader` (`ls_subrender` runtime installation), without introducing a
//! circular dependency between them.

/// A direct `E8 rel32` call instruction in title code, verified by its five bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallSite {
    pub rva: usize,
    pub bytes: [u8; 5],
}

/// What a table is addressed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// The TLS index byte plus the flag byte: six elements in the build.
    Slot,
    /// The TLS index byte: five elements in the build.
    Worker,
    /// The thread's number among the recording threads (0, 1, 2, ...).
    Thread,
    /// The number of tasks under way when a task is made.
    Rank,
}

/// What an added thread's element of a table starts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Zero,
    /// Every byte 0xFF: the title's initialisers set the build's elements
    /// to -1, one by one.
    Ones,
    /// The bytes of the build's last element when the recording threads are
    /// first started: until then nothing has addressed that element by
    /// itself, so it holds what the title's initialisers and its "every
    /// element" code made of each.
    Copy,
}

/// A static table of the title's with an element per recording thread.
#[derive(Debug, Clone, Copy)]
pub struct Table {
    /// Its offset in the image and its length there.
    pub rva: usize,
    pub len: usize,
    /// An element's size.
    pub stride: usize,
    /// Where in the table each row's first element lies: one row, or
    /// several the code reaches from the first one's address.
    pub rows: &'static [usize],
    pub by: By,
    pub fill: Fill,
    /// How many instructions of the build address it.
    pub sites: u32,
    /// Instructions that reach it from an address outside it.
    pub extra: &'static [u32],
    /// 32-bit displacements that reach it from a register holding the
    /// address of an object it lies in, which stays: where, and the value.
    pub fields: &'static [(u32, i32)],
    /// Offsets in an element of pointers into the element itself, which a
    /// copy of it has to have aimed at the copy.
    pub fix: &'static [usize],
}

/// Title code rewritten in place: where, and the bytes there.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub rva: usize,
    pub old: &'static [u8],
}

/// What is done for the added threads' elements after a call of the
/// title's that finishes the build's last element of an array (its rcx).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The same call with each added element's address.
    Call,
    /// The last element's bytes copied to each added one: the title makes
    /// the elements alike and copies them itself with memcpy (viewports).
    Copy,
}

/// A call in code that builds or rewrites an array by worker or by slot
/// element by element, written out five or six times: the one on the last
/// element.
#[derive(Debug, Clone, Copy)]
pub struct Built {
    pub call: CallSite,
    pub stride: usize,
    pub by: By,
    pub act: Act,
    /// Where the last element of each array the code has just finished
    /// lies from the call's rcx.
    pub rows: &'static [isize],
    /// The array among `tables` the added elements are in, where the
    /// call's rcx is not its last element (a temporary the title then
    /// stores from).
    pub into: Option<usize>,
}

/// The seven viewports the title allocates for "the thread's slot, or the
/// one after it while the thread has a current viewport", all alike: the
/// added threads' are allocated after the function that makes them and
/// copied from the last after the one that refreshes them.
#[derive(Debug, Clone, Copy)]
pub struct SlotViewports {
    /// The table of their pointers among `tables`.
    pub table: usize,
    pub create: usize,
    pub refresh: usize,
    /// `xmem_new16(size) -> address`, and a viewport's size.
    pub allocate: usize,
    pub size: usize,
}

/// The queue object of async compute, which ends with an event per slot:
/// it is made longer and the added slots' events are made after its
/// constructor.
#[derive(Debug, Clone, Copy)]
pub struct AsyncQueue {
    /// `mov ecx, size` before the allocation and `mov edx, size` before the
    /// sized free.
    pub alloc: Site,
    pub free: Site,
    pub size: usize,
    /// The call of its constructor (`this`).
    pub construct: CallSite,
    /// The events' offset in the object (by slot) and
    /// `frame_event_create_auto() -> handle`.
    pub events_at: usize,
    pub event_create: usize,
}

/// The particle manager's three arrays by worker, which lie inside the
/// object: the object is made longer and the arrays are used at its end.
#[derive(Debug, Clone, Copy)]
pub struct Particles {
    /// `mov ecx, size` before the allocation and `mov edx, size` before the
    /// sized free.
    pub alloc: Site,
    pub free: Site,
    pub size: usize,
    /// The constructor (`this`), which fills the arrays where the build has
    /// them.
    pub constructor: usize,
    /// Each array's offset in the object, its element's size and the byte
    /// its elements are filled with.
    pub arrays: [(usize, usize, u8); 3],
    /// The 32-bit displacements that address an array: offset in the image,
    /// and which array.
    pub uses: &'static [(usize, usize)],
}

#[derive(Debug, Clone, Copy)]
pub struct Subrender {
    pub tables: &'static [Table],
    /// The table of wait semaphores among `tables`, and
    /// `frame_sema_create(initial) -> handle`.
    pub wait_semaphores: usize,
    pub semaphore_create: usize,
    /// Functions that change every slot when called off a recording thread
    /// (`victory_loader::replay`), each with 0 (it is run again for an
    /// added slot) or the dirty bits it sets in every slot while it stores
    /// to the first only (they are set in the added slots' words). And the
    /// table of the dirty words among `tables`: three rows of a word per
    /// slot.
    pub replay: &'static [(usize, u32)],
    pub dirty_words: usize,
    /// `frame_run_render_phases(list)`: its first call makes the recording
    /// threads.
    pub run_phases: usize,
    /// `mov [count], 5`: the immediate is the instruction's last four bytes.
    pub count: Site,
    /// In `frame_subrender_worker_main`, `mov byte [rax + flag], 1` with the
    /// thread's number in sil and its TLS block in rax; rsi is not read
    /// again.
    pub index_store: Site,
    /// In `frame_worker_tagged_wait_q`, `movzx r10d, byte [rax + index]`:
    /// r10 becomes the waiter's tag (less one) and its semaphore's number.
    pub tag_index: Site,
    /// `cmp reg, 4`: the highest rank that has a page reservation.
    pub rank_bounds: [Site; 3],
    /// `mov byte [g_rdev_async_compute_enabled_q], 1`.
    pub async_compute: Site,
    pub async_queue: AsyncQueue,
    /// `mov byte [mask], 0x1F`: a bit for each recording thread's context,
    /// which takes its "queue slot" (`ctx+0x12300`) from this mask when it
    /// is made; a context without one indexes with -1. The mask is a byte,
    /// so the recording threads are eight at most.
    pub context_slots: Site,
    /// A texture's state record has two pointers per queue slot, five of
    /// each (`first_use_rec` at +0, `worker_xrec` at +0x28): the six
    /// instructions that address them by the slot, in this order: in
    /// `gctx_record_first_use` the load of the first into r12, its store
    /// from r12 and the clearing of the second (record r13, slot rdi); in
    /// `gctx_worker_xrec_get_or_alloc` the load of the second into rbx, its
    /// store from rbx and the clearing of the first (record r14, slot r12).
    pub track_slots: [Site; 6],
    /// The local lights' shadow maps keep a view of each depth target for
    /// each of five recording threads (`[12 rows][5]` of {views, count}, 16
    /// bytes each, by the index byte): the two places in
    /// `rtgt_shadow_zcm_copy_map_q` that take this thread's view, `mov rax,
    /// [rax + rdx]` (rax 16 times the index byte, rdx the row) and the load
    /// of view rcx into r12 at the first, into r15 at the second.
    pub shadow_views: [Site; 2],
    /// In `tex_alloc_state_track`, the call that clears a record just
    /// allocated (rcx).
    pub track_made: CallSite,
    pub built: &'static [Built],
    pub slot_viewports: SlotViewports,
    /// Sizes of objects that end, or are made to end, with an array by
    /// worker (`mov ecx, size` at the allocation, `mov edx, size` at the
    /// sized free), and the size that holds the added elements.
    pub grown: &'static [(Site, u32)],
    /// A function that sets every element of a table (its number in
    /// `tables`) to -1, the build's five by name: the layer does it for the
    /// added ones after it.
    pub reset: (usize, usize),
    pub particles: Particles,
    /// Offsets of the flag and the index bytes in the TLS block.
    pub flag_at: usize,
    pub index_at: usize,
    /// The index bytes of the threads that can be added, in order.
    pub added: &'static [u8],
}
