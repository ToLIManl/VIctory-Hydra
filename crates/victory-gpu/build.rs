//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything, and compiles the 21 offline non-RT
//! HLSL replacement shaders (`shaders/replace/`) via `dxc.exe` for S11-B.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// Exact 21 non-RT HLSL replacement shaders (20 from S11 + 1 v1.2.0 water tile
/// generator `1aa247ed3653b616` `TV_GenerateTiles`).
/// ZERO RT shaders, ZERO `b8f3f7979d6bbc50` (handled by `lds_batch`), ZERO AMD-only paths.
const REPLACE_SHADERS: [(&str, &str, &str, &str); 21] = [
    ("191ecaed66eea3b1", "compute", "cs_6_6", "CS_ShadowRenderTiledCascades"),
    ("6871d6e4b3ac9a10", "compute", "cs_6_6", "CS_TransmissionVolumetrics"),
    ("926c46bab3b86bd6", "compute", "cs_6_6", "CS_TransmissionVolumetricsSubmerged"),
    ("a10179ab7eda0dc3", "compute", "cs_6_6", "CS_TransmissionVolumetrics_VolumePortalsOnly"),
    ("b1eb5db361c10621", "compute", "cs_6_6", "CS_DenoiseShadowMaskPoissonDisc"),
    ("c07823591d4c66c0", "compute", "cs_6_6", "CS_DenoiseShadowMaskPoissonDisc_Packed"),
    ("7c649c422f6208e4", "pixel",   "ps_6_6", "PS_Composite"),
    ("c3f65a5eb6b8cbb3", "pixel",   "ps_6_6", "PS_FogVolumeProxy"),
    ("c4183d3cbee28e8e", "compute", "cs_6_6", "CS_ProjDecalResolve_Vectorized"),
    ("e4a9f58e3acfcf7b", "compute", "cs_6_6", "CS_ProjDecalResolve_Scalarized"),
    ("b96880482a17f632", "compute", "cs_6_6", "CS_ProjDecalReduceClassification_Vectorized"),
    ("1f1fbd86759b3da2", "compute", "cs_6_6", "CS_ProjDecalReduceClassification_Scalarized"),
    ("2561af9577c47289", "compute", "cs_6_6", "ptfx_CS_lightAtlas_Sprite"),
    ("7c1419b5888b6d38", "compute", "cs_6_6", "CS_Gather_Classified_4"),
    ("136986812880cead", "compute", "cs_6_6", "CS_GatherDensityAreaForReadBack"),
    ("a1bf269d5b19f025", "compute", "cs_6_6", "CS_SortRayTiles"),
    ("d3c330847c597f3c", "compute", "cs_6_6", "CS_ClassifyTilesOptimised_v2"),
    ("ecbdc68c0c21db6f", "compute", "cs_6_6", "CS_ClassifyTilesOptimised_BoundsCheck_v2"),
    ("07fb4c723c4241ed", "compute", "cs_6_6", "CS_CombineFacingCountWithNearPlaneContribution_neither"),
    ("d72397c79be4bd1a", "compute", "cs_6_6", "CS_CombineFacingCountWithNearPlaneContribution_BoundsCheck"),
    ("1aa247ed3653b616", "compute", "cs_6_6", "TV_GenerateTiles"),
];

/// Victory runtime ABI variants compiled offline:
/// `(dir_name, VICTORY_VIEW_HEAP_SIZE, VICTORY_VIEW_REMAP_MODE, ls_stage)`.
/// Matches `descriptor::host::{PORTABLE_VIEWS, UNCAPPED_VIEWS}`,
/// `victory_shader::emit::ViewRemapMode::{Off, Tail, TailRing}`, and
/// `VICTORY_LS_STAGE=1` (`shaders/replace/ls_stage/` with native `t252`/`t253` + `HEAP_VIEW_SLOT=606_783`).
const ABI_VARIANTS: [(&str, u32, u32, bool); 5] = [
    ("portable_off",       1_000_000, 0, false),
    ("portable_tail",      1_000_000, 1, false),
    ("portable_tail_ring", 1_000_000, 3, false),
    ("wide_off",           2_097_152, 0, false),
    ("ls_stage",           1_000_000, 0, true),
];

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            // `emit/by_hash/*.rs` are pure per-hash data tables; their rules
            // are keyed per program via `victory_shader::emit::rules_for`.
            if path.file_name().and_then(|n| n.to_str()) == Some("by_hash") {
                continue;
            }
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn has_valid_dxbc_header(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    bytes.len() >= 32 && &bytes[..4] == b"DXBC"
}

fn find_dxc() -> PathBuf {
    for var in ["DXC_PATH", "DXC"] {
        if let Some(named) = std::env::var_os(var).filter(|d| !d.is_empty()) {
            return PathBuf::from(named);
        }
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut with_validator: Vec<PathBuf> = Vec::new();
        let mut without_validator: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(kits).into_iter().flatten().flatten() {
            let x64 = entry.path().join("x64");
            let exe = x64.join("dxc.exe");
            if exe.is_file() {
                if x64.join("dxil.dll").is_file() {
                    with_validator.push(exe);
                } else {
                    without_validator.push(exe);
                }
            }
        }
        with_validator.sort();
        if let Some(newest) = with_validator.pop() {
            return newest;
        }
        without_validator.sort();
        if let Some(newest) = without_validator.pop() {
            return newest;
        }
    }
    PathBuf::from("dxc")
}

fn compile_hlsl(
    dxc: &Path,
    include_dir: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    heap_size: u32,
    remap_mode: u32,
    ls_stage: bool,
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut cmd = Command::new(dxc);
    cmd.args([
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-O3",
        "-Qstrip_reflect",
    ])
    .arg("-I")
    .arg(include_dir);
    if ls_stage {
        cmd.arg(format!("-DLARP_VIEW_HEAP_SIZE={heap_size}u"));
    } else {
        cmd.arg(format!("-DVICTORY_VIEW_HEAP_SIZE={heap_size}u"))
            .arg(format!("-DVICTORY_VIEW_REMAP_MODE={remap_mode}"));
    }
    let run = cmd
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) failed to start: {e}; set DXC_PATH", dxc.display()))?;
    if !run.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{} (heap={heap_size}, remap={remap_mode}, ls_stage={ls_stage}):\n{}",
            from.display(),
            String::from_utf8_lossy(&run.stderr)
        ));
    }
    let bytes = std::fs::read(&part)
        .map_err(|e| format!("failed to read dxc output {}: {e}", part.display()))?;
    if bytes.len() < 32 || &bytes[..4] != b"DXBC" {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{}: invalid DXIL output ({} bytes, missing DXBC header)",
            from.display(),
            bytes.len()
        ));
    }
    if to.exists() {
        let _ = std::fs::remove_file(to);
    }
    std::fs::rename(&part, to)
        .map_err(|e| format!("rename {} -> {}: {e}", part.display(), to.display()))
}

fn compile_replacement_shaders(root: &Path) {
    let replace_dir = root.join("shaders").join("replace");
    let ls_stage_dir = replace_dir.join("ls_stage");
    let header_path = replace_dir.join("view_heap_layout.hlsli");
    let ls_header_path = ls_stage_dir.join("view_heap_layout.hlsli");
    println!("cargo:rerun-if-changed={}", header_path.display());
    println!("cargo:rerun-if-changed={}", ls_header_path.display());
    println!("cargo:rerun-if-env-changed=DXC_PATH");
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=VICTORY_DXC_JOBS");

    let header_mtime = modified(&header_path).unwrap_or_else(|| {
        panic!(
            "missing S11-B Victory ABI header: {}",
            header_path.display()
        )
    });
    let ls_header_mtime = modified(&ls_header_path).unwrap_or_else(|| {
        panic!(
            "missing S11-B LsStage ABI header: {}",
            ls_header_path.display()
        )
    });

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let dxil_root = out_dir.join("shader_replace");

    struct Job {
        include_dir: PathBuf,
        from: PathBuf,
        to: PathBuf,
        profile: &'static str,
        heap_size: u32,
        remap_mode: u32,
        ls_stage: bool,
    }

    let mut jobs: Vec<Job> = Vec::new();
    for &(hash, stage, profile, _rage_name) in &REPLACE_SHADERS {
        let src_non_ls = replace_dir.join(format!("{hash}.{stage}.hlsl"));
        let src_ls = ls_stage_dir.join(format!("{hash}.{stage}.hlsl"));
        println!("cargo:rerun-if-changed={}", src_non_ls.display());
        println!("cargo:rerun-if-changed={}", src_ls.display());
        let src_mtime = modified(&src_non_ls).unwrap_or_else(|| {
            panic!("missing S11-B replacement HLSL source: {}", src_non_ls.display())
        });
        let ls_src_mtime = modified(&src_ls).unwrap_or_else(|| {
            panic!("missing S11-B LsStage HLSL source: {}", src_ls.display())
        });
        let newest_non_ls = src_mtime.max(header_mtime);
        let newest_ls = ls_src_mtime.max(ls_header_mtime);
        for &(variant_dir, heap_size, remap_mode, ls_stage) in &ABI_VARIANTS {
            let dir = dxil_root.join(variant_dir);
            std::fs::create_dir_all(&dir)
                .unwrap_or_else(|e| panic!("create_dir_all {}: {e}", dir.display()));
            let to = dir.join(format!("{hash}.{stage}.dxil"));
            let (inc, src, newest_input) = if ls_stage {
                (&ls_stage_dir, &src_ls, newest_ls)
            } else {
                (&replace_dir, &src_non_ls, newest_non_ls)
            };
            let up_to_date = modified(&to).is_some_and(|m| m >= newest_input)
                && has_valid_dxbc_header(&to);
            if !up_to_date {
                jobs.push(Job {
                    include_dir: inc.clone(),
                    from: src.clone(),
                    to,
                    profile,
                    heap_size,
                    remap_mode,
                    ls_stage,
                });
            }
        }
    }

    if !jobs.is_empty() {
        let dxc = find_dxc();
        const HEAVY_SHADER_BYTES: u64 = 150 * 1024;
        let (serial_jobs, parallel_jobs): (Vec<Job>, Vec<Job>) = jobs
            .into_iter()
            .partition(|j| std::fs::metadata(&j.from).is_ok_and(|m| m.len() > HEAVY_SHADER_BYTES));

        let mut failed: Vec<String> = Vec::new();
        for job in &serial_jobs {
            if let Err(e) = compile_hlsl(
                &dxc,
                &job.include_dir,
                &job.from,
                &job.to,
                job.profile,
                job.heap_size,
                job.remap_mode,
                job.ls_stage,
            ) {
                failed.push(e);
            }
        }

        if !parallel_jobs.is_empty() {
            let max_workers = std::env::var("VICTORY_DXC_JOBS")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .map_or_else(
                    || std::thread::available_parallelism().map_or(2, |n| n.get().min(4)),
                    |n| n.clamp(1, 16),
                );
            let workers = max_workers.min(parallel_jobs.len());
            let next = AtomicUsize::new(0);
            let errors = Mutex::new(Vec::new());
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = parallel_jobs.get(idx) else {
                            break;
                        };
                        if let Err(e) = compile_hlsl(
                            &dxc,
                            &job.include_dir,
                            &job.from,
                            &job.to,
                            job.profile,
                            job.heap_size,
                            job.remap_mode,
                            job.ls_stage,
                        ) {
                            errors.lock().unwrap().push((idx, e));
                        }
                    });
                }
            });
            let mut errors = errors.into_inner().unwrap();
            errors.sort_by_key(|(idx, _)| *idx);
            failed.extend(errors.into_iter().map(|(_, e)| e));
        }

        assert!(
            failed.is_empty(),
            "S11-B replacement HLSL compilation failed:\n{}",
            failed.join("\n")
        );
    }

    // Generate embedded table of all 21 shaders x 5 ABI variants in OUT_DIR.
    let mut generated = String::from(
        "// Auto-generated by crates/victory-gpu/build.rs — 21 non-RT HLSL replacements (S11-B).\n\
         pub(crate) const EMBEDDED: [EmbeddedShader; 21] = [\n",
    );
    for &(hash, stage, _profile, rage_name) in &REPLACE_SHADERS {
        let kind = match stage {
            "compute" => "victory_shader::ShaderKind::Compute",
            "pixel" => "victory_shader::ShaderKind::Pixel",
            other => panic!("unexpected S11-B stage: {other}"),
        };
        let hash_u64 = u64::from_str_radix(hash, 16).expect("16 hex digits");
        let _ = writeln!(generated, "    EmbeddedShader {{");
        let _ = writeln!(generated, "        hash: \"{hash}\",");
        let _ = writeln!(generated, "        hash_u64: 0x{hash_u64:016x}u64,");
        let _ = writeln!(generated, "        stage: \"{stage}\",");
        let _ = writeln!(generated, "        kind: {kind},");
        let _ = writeln!(generated, "        rage_name: \"{rage_name}\",");
        for &(variant_dir, _, _, _) in &ABI_VARIANTS {
            let path = dxil_root.join(variant_dir).join(format!("{hash}.{stage}.dxil"));
            assert!(
                has_valid_dxbc_header(&path),
                "missing or invalid compiled DXIL: {}",
                path.display()
            );
            let _ = writeln!(
                generated,
                "        {variant_dir}: include_bytes!({:?}),",
                path.display().to_string()
            );
        }
        let _ = writeln!(generated, "    }},");
    }
    generated.push_str("];\n");

    let gen_path = out_dir.join("shader_replace_embedded.rs");
    let unchanged = std::fs::read_to_string(&gen_path).is_ok_and(|old| old == generated);
    if !unchanged {
        std::fs::write(&gen_path, generated)
            .unwrap_or_else(|e| panic!("write {}: {e}", gen_path.display()));
    }
}

fn main() {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.join("..");
    let root = crates.join("..");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("victory-shader/Cargo.toml"),
        here.join("src/shader_cache.rs"),
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("victory-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    files(&source, &mut all);
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        // Names and line endings as they are in every checkout.
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bytes: Vec<u8> = std::fs::read(path).unwrap_or_default().into_iter().filter(|&b| b != 13).collect();
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    println!("cargo:rerun-if-changed=build.rs");
    // The build the F3 panel names: `VICTORY_BUILD_NAME` when set, else the
    // release tag it was built at (v2026.11.28.03), with the commits since
    // when it was built later (v2026.11.28.03-290), else the commit.
    println!("cargo:rerun-if-env-changed=VICTORY_BUILD_NAME");
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&here)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    for path in ["HEAD", "logs/HEAD", "packed-refs", "refs/tags"] {
        if let Some(p) = git(&["rev-parse", "--path-format=absolute", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    let build = std::env::var("VICTORY_BUILD_NAME").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| {
        match git(&["describe", "--tags", "--match", "v20*", "--long", "HEAD"]) {
            // tag-commits-gHASH
            Some(d) => {
                let mut parts = d.rsplitn(3, '-');
                let (_, since, tag) = (parts.next(), parts.next().unwrap_or("0"), parts.next().unwrap_or(&d));
                if since == "0" { tag.to_owned() } else { format!("{tag}-{since}") }
            }
            None => git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_else(|| "unknown".to_owned()),
        }
    });
    println!("cargo:rustc-env=VICTORY_BUILD={build}");
    println!("cargo:rustc-env=VICTORY_TRANSLATOR={}", hash.finalize().to_hex());

    compile_replacement_shaders(&root);

    // Compiles D3D12 Memory Allocator and the layer's C shim (`d3d12ma/`) for `src/texheap.rs`.
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .include("d3d12ma")
            .file("d3d12ma/D3D12MemAlloc.cpp")
            .file("d3d12ma/shim.cpp")
            .warnings(false)
            .compile("victory_d3d12ma");
    }
}
