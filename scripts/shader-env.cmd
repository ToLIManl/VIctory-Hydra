:: Shared shader-translation and pipeline-library environment defaults.
:: Sourced by both Play-VIctory.cmd and Warm-Shaders.cmd so offline pre-compilation
:: always produces the exact same shader_cache.rs key that the game loads at runtime.

if not defined VICTORY_SHADER_OPT set "VICTORY_SHADER_OPT=4031"
if not defined VICTORY_LDS_ANALYZE set "VICTORY_LDS_ANALYZE=1"
if not defined VICTORY_LDS_WRITE_ONLY_OK set "VICTORY_LDS_WRITE_ONLY_OK=1"
if not defined VICTORY_MESH_LAUNCH set "VICTORY_MESH_LAUNCH=1"
if not defined VICTORY_SHADER_FAST_BITS set "VICTORY_SHADER_FAST_BITS=24"
if not defined VICTORY_NAN_SCRUB set "VICTORY_NAN_SCRUB=1"
if not defined VICTORY_EARLY_DEPTH set "VICTORY_EARLY_DEPTH=1"
if not defined VICTORY_WAVE_ZERO_MASK set "VICTORY_WAVE_ZERO_MASK=1"
if not defined VICTORY_RESINFO_MIP_BOUNDS set "VICTORY_RESINFO_MIP_BOUNDS=1"
if not defined VICTORY_RESINFO_SHAPE set "VICTORY_RESINFO_SHAPE=1"
if not defined VICTORY_RESINFO_MSAA set "VICTORY_RESINFO_MSAA=1"
if not defined VICTORY_RESINFO_D16 set "VICTORY_RESINFO_D16=1"
if not defined VICTORY_COMPUTE_WINDOW_COHERENCE set "VICTORY_COMPUTE_WINDOW_COHERENCE=1"
if not defined VICTORY_LIBRARY_STATIC_SAMPLERS set "VICTORY_LIBRARY_STATIC_SAMPLERS=1"
