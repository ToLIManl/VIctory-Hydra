#ifndef LARP_VIEW_HEAP_LAYOUT_INCLUDED
#define LARP_VIEW_HEAP_LAYOUT_INCLUDED

// Victory S8 (VICTORY_LS_STAGE=1) view-heap layout matching descriptor::host::title_end
// and its reserved SINGLES (1<<17) and STAGED (1<<18) regions (PORTABLE_VIEWS = 1_000_000).
#ifndef LARP_VIEW_HEAP_SIZE
#define LARP_VIEW_HEAP_SIZE 1000000u
#endif
static const uint NULL_SLOT = LARP_VIEW_HEAP_SIZE - 1u;
static const uint TITLE_LIMIT = NULL_SLOT - 1u - (1u << 17u) - (1u << 18u);
static const uint HEAP_VIEW_SLOT = TITLE_LIMIT + 1u;
// Victory dispatches directly without split-dispatch USER_GROUP_BASE (Other(0x104)).
static const uint VICTORY_GROUP_BASE = 0u;

#endif
