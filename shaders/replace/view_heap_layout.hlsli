#ifndef VICTORY_VIEW_HEAP_LAYOUT_INCLUDED
#define VICTORY_VIEW_HEAP_LAYOUT_INCLUDED

// Victory runtime ABI shim for offline-compiled non-RT replacement shaders
// (Subsystem S11-B, ported from gamingwithhomie/larp v1.2.0).
//
// Verified 1:1 against wt_ls_s11b sources:
// - USER_DATA_SPACE = 0, SAMPLER_SPACE = 0, ROOT_CBV_SPACE = 1
//     crates/victory-shader/src/emit/shader.rs:9,11,14
//     crates/victory-gpu/src/pipeline/host.rs:655,713
// - PORTABLE_VIEWS = 1_000_000 (NULL_SLOT = 999_999)
//     crates/victory-gpu/src/descriptor/host.rs:4060,4161,4168
//     crates/victory-shader/src/emit/shader.rs:331
// - UNCAPPED_VIEWS = 1 << 21 = 2_097_152 (NULL_SLOT = 2_097_151)
//     crates/victory-gpu/src/descriptor/host.rs:4066,4158,4168
// - Tail / TailRing logical-to-physical slot remap constants:
//     TAIL_REMAP_LOWER_END   = 737_280    (shader.rs:325)
//     TAIL_REMAP_UPPER_START = 1_236_992  (shader.rs:327)
//     TAIL_REMAP_SHIFT       = 499_712    (shader.rs:329)
//     TAIL_REMAP_NULL_SLOT   = 999_999    (shader.rs:331)
//     TAIL_REMAP_UPPER_END   = 1_245_184  (shader.rs:333)
//     TAIL_RING_PHYS_START   = 745_472    (shader.rs:335)
//     TAIL_RING_WINDOW       = 65_536     (shader.rs:337)
//     TAIL_RING_MASK         = 65_535     (shader.rs:339)
//     TAIL_RING_DYN_SHIFT    = 434_176    (shader.rs:341)
// - Table descriptors: Victory has NO S8 table_lists (t252 is SLOT_TABLE_STRIDES,
//     shader.rs:31) and NO view_shifts (t253 is unbound, pipeline/host.rs:692-699).
//     RootType::Table user-data dwords hold direct view-heap byte offsets (slot * 32,
//     draw.rs:2938), so descriptor at byte `b` in table `ud` is logical slot
//     `(ud + b) >> 5`, mapped via `victory_remap_slot`.
// - CBV descriptors: Victory creates D3D12 CBVs (`CreateConstantBufferView`,
//     descriptor/host.rs:7340) at the view-heap slot (no inline `HEAP_VIEW_SLOT`
//     bit-31 packing). CBV loads use `ConstantBuffer<VictoryCbvData>` so DXC emits
//     `dx.op.cbufferLoadLegacy` matching the CBV descriptor type 1:1.
// - Dispatch group base: Victory has no `Other(0x104)` split-dispatch `USER_GROUP_BASE`
//     (`0x104` is `USER_ROOT_ADDRESS` in shader.rs:198; `draw.rs:5849` dispatches
//     directly), so `VICTORY_GROUP_BASE = 0u`.

#ifndef VICTORY_VIEW_HEAP_SIZE
#define VICTORY_VIEW_HEAP_SIZE 1000000u
#endif

// 0 = ViewRemapMode::Off, 1 = ViewRemapMode::Tail, 3 = ViewRemapMode::TailRing
#ifndef VICTORY_VIEW_REMAP_MODE
#define VICTORY_VIEW_REMAP_MODE 0
#endif

static const uint NULL_SLOT = VICTORY_VIEW_HEAP_SIZE - 1u;
static const uint TITLE_LIMIT = NULL_SLOT;
static const uint HEAP_VIEW_SLOT = NULL_SLOT;
static const uint VICTORY_GROUP_BASE = 0u;

static const uint VICTORY_TAIL_LOWER_END = 737280u;
static const uint VICTORY_TAIL_UPPER_START = 1236992u;
static const uint VICTORY_TAIL_SHIFT = 499712u;
static const uint VICTORY_TAIL_UPPER_END = 1245184u;
static const uint VICTORY_TAIL_RING_PHYS_START = 745472u;
static const uint VICTORY_TAIL_RING_MASK = 65535u;
static const uint VICTORY_TAIL_RING_DYN_SHIFT = 434176u;

uint victory_remap_slot(uint index)
{
#if VICTORY_VIEW_REMAP_MODE == 1
    // ViewRemapMode::Tail (crates/victory-shader/src/emit/shader.rs:349-362, 978-1005)
    if (index < VICTORY_TAIL_LOWER_END) return index;
    if (index >= VICTORY_TAIL_UPPER_START) return min(index - VICTORY_TAIL_SHIFT, NULL_SLOT);
    return NULL_SLOT;
#elif VICTORY_VIEW_REMAP_MODE == 3
    // ViewRemapMode::TailRing (crates/victory-shader/src/emit/shader.rs:371-386, 1006-1051)
    if (index < VICTORY_TAIL_LOWER_END) return index;
    if (index < VICTORY_TAIL_UPPER_START)
        return VICTORY_TAIL_RING_PHYS_START + ((index - VICTORY_TAIL_LOWER_END) & VICTORY_TAIL_RING_MASK);
    if (index < VICTORY_TAIL_UPPER_END) return index - VICTORY_TAIL_SHIFT;
    return min(index - VICTORY_TAIL_RING_DYN_SHIFT, NULL_SLOT);
#else
    // ViewRemapMode::Off (crates/victory-shader/src/emit/shader.rs:1052-1066)
    return min(index, NULL_SLOT);
#endif
}

// Replaces larp's `ByteAddressBuffer table_lists : register(t252, space1)` with
// zero root SRV bindings: byte_offset is `((table_byte_off + b) >> 5) << 2`, so
// `byte_offset >> 2` is the exact logical view-heap slot.
struct VictoryTableListsShim
{
    uint Load(uint byte_offset)
    {
        return victory_remap_slot(byte_offset >> 2u);
    }
};

// Replaces larp's `ByteAddressBuffer view_shifts : register(t253, space1)` with
// zero root SRV bindings (default `wd1_view_start() == false` -> shift is 0).
struct VictoryViewShiftsShim
{
    uint Load(uint byte_offset)
    {
        return 0u;
    }
};

// D3D12 CBV view (max 64 KiB = 4096 x 16-byte rows, matching `lower.rs:8548`
// and `descriptor/host.rs:7340` `CreateConstantBufferView`).
struct VictoryCbvData
{
    uint4 rows[4096];
};

struct VictoryCbvBuffer
{
    uint slot;

    uint Load(uint byte_off)
    {
        ConstantBuffer<VictoryCbvData> cb = ResourceDescriptorHeap[slot];
        uint row_idx = min(byte_off >> 4u, 4095u);
        return cb.rows[row_idx][(byte_off >> 2u) & 3u];
    }

    uint2 Load2(uint byte_off)
    {
        return uint2(Load(byte_off), Load(byte_off + 4u));
    }

    uint3 Load3(uint byte_off)
    {
        return uint3(Load(byte_off), Load(byte_off + 4u), Load(byte_off + 8u));
    }

    uint4 Load4(uint byte_off)
    {
        ConstantBuffer<VictoryCbvData> cb = ResourceDescriptorHeap[slot];
        if ((byte_off & 15u) == 0u)
            return cb.rows[min(byte_off >> 4u, 4095u)];
        return uint4(Load(byte_off), Load(byte_off + 4u), Load(byte_off + 8u), Load(byte_off + 12u));
    }
};

VictoryCbvBuffer victory_cbv(uint slot)
{
    VictoryCbvBuffer b;
    b.slot = slot;
    return b;
}

uint victory_cbv_u32(uint slot, uint byte_off)
{
    return victory_cbv(slot).Load(byte_off);
}

#endif
