use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "VICTORY_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(windows)]
fn apply_menu_settings() {
    use std::path::PathBuf;

    // Automated benchmarks stay isolated from interactive F1 settings.
    if std::env::var_os("VICTORY_BENCH_WORLD_S").is_some() {
        return;
    }

    let path = std::env::var_os("VICTORY_MENU_FILE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|d| d.join("victory-settings.txt")))
        });
    let Some(path) = path else { return };
    // SAFETY: single-threaded startup before any worker threads are spawned.
    unsafe {
        if std::env::var_os("VICTORY_MENU_FILE").is_none() {
            std::env::set_var("VICTORY_MENU_FILE", &path);
        }
    }

    let mut saved: Vec<(String, String)> = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&path) {
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.starts_with("VICTORY_") {
                    saved.push((k.to_owned(), v.to_owned()));
                }
            }
        }
        if !saved.is_empty() {
            println!("settings       loaded {} override(s) from {}", saved.len(), path.display());
        }
    }

    let find_saved = |key: &str| {
        saved
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };

    // Apply direct layer switches first, logging every key that overrides an existing env value.
    // SAFETY: single-threaded startup.
    unsafe {
        let mut overridden: Vec<String> = Vec::new();
        for (k, v) in &saved {
            if k.starts_with("VICTORY_MENU_") {
                continue;
            }
            let prev = std::env::var(k).ok();
            if v.is_empty() {
                if let Some(old) = prev {
                    overridden.push(format!("{k}=<unset> (was {old})"));
                }
                std::env::remove_var(k);
            } else {
                if prev.as_deref() != Some(v.as_str()) {
                    match prev {
                        Some(old) => overridden.push(format!("{k}={v} (was {old})")),
                        None => overridden.push(format!("{k}={v}")),
                    }
                }
                std::env::set_var(k, v);
            }
        }
        if !overridden.is_empty() {
            println!("settings       F1 overrides: {}", overridden.join(", "));
        }

        if let Some(dlss) = find_saved("VICTORY_MENU_DLSS") {
            match dlss.to_ascii_lowercase().as_str() {
                "off" => {
                    std::env::set_var("VICTORY_DLSS", "0");
                    std::env::remove_var("VICTORY_DLSS_MODE");
                }
                mode @ ("quality" | "balanced" | "performance" | "ultraperformance" | "dlaa") => {
                    std::env::set_var("VICTORY_DLSS", "1");
                    std::env::set_var("VICTORY_DLSS_MODE", mode);
                }
                _ => {}
            }
        }

        let fg_type = find_saved("VICTORY_MENU_FG_TYPE").map(str::to_ascii_lowercase);
        if let Some(kind) = fg_type.as_deref() {
            match kind {
                "fsr" => {
                    std::env::set_var("VICTORY_FRAMEGEN", "0");
                    std::env::set_var("VICTORY_FSR_FRAMEGEN", "1");
                }
                "dlss" => {
                    std::env::set_var("VICTORY_FRAMEGEN", "1");
                    std::env::set_var("VICTORY_FSR_FRAMEGEN", "0");
                }
                "auto" => {
                    std::env::set_var("VICTORY_FRAMEGEN", "1");
                    std::env::set_var("VICTORY_FSR_FRAMEGEN", "1");
                }
                _ => {}
            }
        }

        if let Some(fg) = find_saved("VICTORY_MENU_FRAMEGEN") {
            let n: u32 = fg.parse().unwrap_or(0);
            std::env::set_var("VICTORY_FRAMEGEN_X", n.to_string());
            if n == 0 {
                // Keep FSR3 / DLSS FG ready so the F1 menu can switch it back on LIVE,
                // and reclaim VRAM headroom for textures while FG is off (Opus B9: 88%).
                if std::env::var_os("VICTORY_FSR_FRAMEGEN").is_none()
                    && std::env::var_os("VICTORY_FIDELITYFX_DIR").is_some()
                {
                    std::env::set_var("VICTORY_FSR_FRAMEGEN", "1");
                }
                if find_saved("VICTORY_TEXTURE_ROOM_PERCENT").is_none()
                    && std::env::var_os("VICTORY_TEXTURE_ROOM_PERCENT").is_none()
                {
                    std::env::set_var("VICTORY_TEXTURE_ROOM_PERCENT", "88");
                }
            } else {
                if fg_type.is_none() {
                    if std::env::var_os("VICTORY_FIDELITYFX_DIR").is_some() {
                        std::env::set_var("VICTORY_FSR_FRAMEGEN", "1");
                    }
                    if std::env::var_os("VICTORY_STREAMLINE_DIR").is_some() {
                        std::env::set_var("VICTORY_FRAMEGEN", "1");
                    }
                }
                if find_saved("VICTORY_TEXTURE_ROOM_PERCENT").is_none() {
                    // Cap at 80% while FG is on so FG buffers keep VRAM headroom,
                    // without raising a lower autotune/user cap (e.g. 70% / 78% on 4-8 GB GPUs).
                    let existing: Option<u32> = std::env::var("VICTORY_TEXTURE_ROOM_PERCENT")
                        .ok()
                        .and_then(|v| v.trim().parse().ok());
                    let target = existing.map_or(80, |v| v.min(80));
                    std::env::set_var("VICTORY_TEXTURE_ROOM_PERCENT", target.to_string());
                }
            }
        }

        if let Some(out) = find_saved("VICTORY_MENU_OUTPUT")
            && !out.is_empty()
        {
            std::env::set_var("VICTORY_OUTPUT", out);
        }

        if let Some(fps) = find_saved("VICTORY_MENU_FPS") {
            match fps {
                "0" | "1000" => std::env::set_var("VICTORY_FRAME_INTERVAL_MS", "0"),
                "30" => std::env::set_var("VICTORY_FRAME_INTERVAL_MS", "33.333"),
                "60" => std::env::set_var("VICTORY_FRAME_INTERVAL_MS", "16.667"),
                "120" => std::env::set_var("VICTORY_FRAME_INTERVAL_MS", "8.333"),
                _ => {}
            }
        }

        // Sync effective runtime values into VICTORY_MENU_* so F1 shows accurate active state.
        let dlss_on = std::env::var("VICTORY_DLSS").is_ok_and(|v| v == "1");
        let dlss_val = if dlss_on {
            std::env::var("VICTORY_DLSS_MODE").unwrap_or_else(|_| "performance".to_owned())
        } else {
            "off".to_owned()
        };
        std::env::set_var("VICTORY_MENU_DLSS", dlss_val);

        let fsr_on = std::env::var("VICTORY_FSR_FRAMEGEN").is_ok_and(|v| v == "1");
        let dlss_fg_on = std::env::var("VICTORY_FRAMEGEN").is_ok_and(|v| v == "1");
        let fg_x = if fsr_on || dlss_fg_on {
            std::env::var("VICTORY_FRAMEGEN_X").unwrap_or_else(|_| "2".to_owned())
        } else {
            "0".to_owned()
        };
        std::env::set_var("VICTORY_MENU_FRAMEGEN", fg_x);

        let fg_kind = match (dlss_fg_on, fsr_on) {
            (true, false) => "dlss",
            (false, true) => "fsr",
            _ => "auto",
        };
        std::env::set_var("VICTORY_MENU_FG_TYPE", fg_kind);

        if let Ok(out) = std::env::var("VICTORY_OUTPUT") {
            std::env::set_var("VICTORY_MENU_OUTPUT", out);
        }
        let fps_val = match std::env::var("VICTORY_FRAME_INTERVAL_MS").as_deref() {
            Ok("0") => "0",
            Ok(v) if v.starts_with("33") => "30",
            Ok(v) if v.starts_with("16") => "60",
            Ok(v) if v.starts_with("8.") => "120",
            _ => "0",
        };
        std::env::set_var("VICTORY_MENU_FPS", fps_val);
        if std::env::var_os("VICTORY_FPS_LINE").is_none() {
            std::env::set_var("VICTORY_FPS_LINE", "1");
        }
        if std::env::var_os("VICTORY_PANEL").is_none() {
            std::env::set_var("VICTORY_PANEL", "0");
        }
        if std::env::var_os("VICTORY_WATER_LIGHT").is_none() {
            std::env::set_var("VICTORY_WATER_LIGHT", "0");
        }
        if std::env::var_os("VICTORY_AMBIENT_SPECULAR").is_none() {
            std::env::set_var("VICTORY_AMBIENT_SPECULAR", "0");
        }
        if std::env::var_os("VICTORY_AMBIENT_SPECULAR_ALPHA").is_none() {
            std::env::set_var("VICTORY_AMBIENT_SPECULAR_ALPHA", "0");
        }
        if std::env::var_os("VICTORY_AMBIENT_ONCE").is_none() {
            std::env::set_var("VICTORY_AMBIENT_ONCE", "0");
        }
        if std::env::var_os("VICTORY_AMBIENT_AIR").is_none() {
            std::env::set_var("VICTORY_AMBIENT_AIR", "0");
        }
        if std::env::var_os("VICTORY_AMBIENT_REFLECT").is_none() {
            let spec_on = std::env::var("VICTORY_AMBIENT_SPECULAR")
                .ok()
                .and_then(|v| v.split(',').next().and_then(|s| s.trim().parse::<f32>().ok()))
                .is_some_and(|v| v > 0.0);
            std::env::set_var("VICTORY_AMBIENT_REFLECT", if spec_on { "0" } else { "0.5" });
        }
        if std::env::var_os("VICTORY_GPU_DETILE").is_none() {
            std::env::set_var("VICTORY_GPU_DETILE", "0");
        }
        if std::env::var_os("VICTORY_PIX").is_none() {
            std::env::set_var("VICTORY_PIX", "0");
        }
        if std::env::var_os("VICTORY_PROF").is_none() {
            std::env::set_var("VICTORY_PROF", "0");
        }
        if std::env::var_os("VICTORY_LOW_SHADOWS").is_none() {
            std::env::set_var("VICTORY_LOW_SHADOWS", "0");
        }
        if std::env::var_os("VICTORY_LOW_VOLUMETRIC").is_none() {
            std::env::set_var("VICTORY_LOW_VOLUMETRIC", "0");
        }
        if std::env::var_os("VICTORY_LOD_SCALE").is_none() {
            std::env::set_var("VICTORY_LOD_SCALE", "0");
        }
        if std::env::var_os("VICTORY_SMALL_CULL").is_none() {
            std::env::set_var("VICTORY_SMALL_CULL", "0");
        }
        if std::env::var_os("VICTORY_VEHICLE_LOD_BIAS").is_none() {
            std::env::set_var("VICTORY_VEHICLE_LOD_BIAS", "0");
        }
    }
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use victory_hle::{HleResolver, HostPolicy};
    use victory_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    victory_hle::modules::lifecycle::wait_for_previous();
    apply_menu_settings();
    let cfg = victory_core::Config::load()?;
    // DLSS Super Resolution & DLSS / AMD FSR 3 Frame Generation (`VICTORY_DLSS`,
    // `VICTORY_FRAMEGEN`, `VICTORY_FSR_FRAMEGEN`): initialized before the host
    // GPU and fails soft if DLLs or GPU features are missing.
    let mut asked = victory_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    asked.series_s = matches!(console, Console::SeriesS);
    let available = victory_hle::streamline::init(&asked);
    for (i, line) in victory_hle::streamline::notice_at_start().iter().enumerate() {
        println!("{}{line}", if i == 0 { "frame gen      " } else { "               " });
    }
    if asked.any() || asked.fsr_framegen {
        println!(
            "upscaling      DLSS {}, DLSS FG {}, FSR 3 FG {}, Reflex {} (mode: {} scale {:.3})",
            if available.dlss { "on" } else if asked.dlss { "asked, not available" } else { "off" },
            if available.framegen { "on" } else if asked.framegen { "asked, not available" } else { "off" },
            if available.fsr_framegen { "on" } else if asked.fsr_framegen { "asked, not available" } else { "off" },
            if available.reflex {
                asked.reflex.name()
            } else if asked.reflex != victory_hle::streamline::ReflexMode::Off {
                "asked, not available"
            } else {
                "off"
            },
            asked.mode.name(),
            asked.mode.scale(),
        );
    }
    if available.dlss || available.framegen || available.fsr_framegen {
        // Ensure the title takes the FidelityFX upscaler path (7) so our
        // interposer receives its upscale dispatches for DLSS SR and depth/MV
        // inputs for frame generation, and match render scale to DLSS mode
        // unless the user explicitly forced a custom render scale.
        // SAFETY: single-threaded startup before title execution.
        unsafe {
            std::env::set_var("VICTORY_UPSCALER", "7");
            if std::env::var_os("VICTORY_RENDER_SCALE").is_none() || available.dlss {
                std::env::set_var("VICTORY_RENDER_SCALE", format!("{:.4}", asked.mode.scale()));
            }
            if available.dlss && std::env::var_os("VICTORY_FFX_SCALE").is_none() {
                std::env::set_var("VICTORY_FFX_SCALE", format!("{:.4}", asked.mode.scale()));
            }
        }
    } else if asked.dlss && !available.dlss && std::env::var_os("VICTORY_RENDER_SCALE").is_none() {
        // DLSS was requested (e.g. Streamline DLLs present) but is unavailable on this GPU
        // (GTX 10/16, AMD, Intel). Fall back to TAAU @ 0.667 instead of rendering native 100%.
        // SAFETY: single-threaded startup before title execution.
        unsafe {
            std::env::set_var("VICTORY_RENDER_SCALE", "0.667");
            if std::env::var_os("VICTORY_UPSCALER").is_none() {
                std::env::set_var("VICTORY_UPSCALER", "6");
            }
        }
        println!("upscaling      DLSS unavailable on this GPU -> fallback TAAU (scale 0.667, upscaler 6)");
    }
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = victory_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match victory_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let images = cfg.cache_subdir("images")?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let image = victory_loader::load(&prepared, &images)?;
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    victory_hle::runtime::set_main_image(image.base());
    victory_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = victory_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    victory_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    victory_hle::modules::files::mount_at('T', &temp);
    victory_hle::runtime::set_title(victory_hle::runtime::Title { storage, ..title });
    victory_hle::console::set(match console {
        Console::SeriesX => victory_hle::console::Console::SeriesX,
        Console::SeriesS => victory_hle::console::Console::SeriesS,
    });
    println!("console        {}", victory_hle::console::current().name());
    let dlls = victory_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        victory_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor VIctory provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (Grand Theft Auto VI 1.0.2.1 at +0x2237178 during
        // System Init, #930) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // VICTORY_SKIP_BINK asks for it (bound as before otherwise); beneath
    // the FidelityFX interposer, which only looks at its own DLL.
    let with_dlls = victory_hle::modules::bink::SkipMovies { inner: &with_dlls };
    let with_dlls = victory_hle::modules::fidelityfx::Interpose { inner: &with_dlls };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { victory_loader::write_sites::apply_asked(&image_name, image.base(), size) };
    }
    // Renderer port #2 (VICTORY_PORT_DESCRIPTORS=1): the title's stores of
    // descriptor records tell the layer their slots.
    #[cfg(windows)]
    if execute && victory_hle::port_descriptors::on() {
        use victory_loader::descriptor_sites::{Hooked, SITES, apply};
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, nothing of it has run yet, and the
        // marks are a static.
        let done = unsafe { apply(image.base(), size, victory_hle::port_descriptors::marks_address(), &SITES) };
        let patched = done.iter().filter(|d| **d == Hooked::Done).count();
        println!("renderer port 2: {patched} of {} descriptor record stores of the title patched", SITES.len());
        victory_hle::port_descriptors::hooked(image.base(), size, patched);
    }
    // The frame rate (VICTORY_FRAME_INTERVAL_MS, off without it): our frame
    // clock ticks at that interval (victory-gpu), and the title is given
    // the matching rate in place of its setting's 30 (VICTORY_TITLE_FPS
    // overrides it; `off` leaves the title alone).
    #[cfg(windows)]
    if execute && let Some(ms) = victory_loader::frame_rate::asked_interval_ms() {
        use victory_loader::frame_rate::{Patched, SITES, apply, title_interval_us, title_rate};
        let asked = std::env::var("VICTORY_TITLE_FPS").ok();
        match title_rate(ms, asked.as_deref()) {
            Some(rate) => {
                let size = image.info().size_of_image as usize;
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let done = unsafe { apply(image.base(), size, rate, &SITES) };
                let patched = done.iter().filter(|d| **d == Patched::Done).count();
                println!(
                    "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched; it asks for {} us at 60 Hz)",
                    SITES.len(),
                    title_interval_us(rate, false)
                );
            }
            None => println!("frame rate: our clock {ms} ms; the title's own rate (30) left as it is"),
        }
    }
    // The output size and render scale (VICTORY_OUTPUT, VICTORY_RENDER_SCALE,
    // VICTORY_UPSCALER; each off without it), plus verified RAGE 9 engine
    // quality overrides (VICTORY_LOW_SHADOWS, VICTORY_LOW_VOLUMETRIC).
    #[cfg(windows)]
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped and nothing of it has run yet.
        unsafe {
            victory_loader::resolution::apply_asked(image.base(), size);
            victory_loader::engine::apply_asked(image.base(), size);
        }
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    victory_loader::report_crashes();
    victory_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    victory_hle::runtime::use_console_timers();
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    victory_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // Start Hydra Control local named pipe (`\\.\pipe\victory_hydra`) before
    // loading host DLLs so `hydra_bridge.asi` can immediately register its game plane.
    victory_gpu::hydra::start(image.base(), image.info().size_of_image as usize);
    // Host DLLs named in `VICTORY_LOAD_DLLS` are notified about the mapped
    // title before any title code runs (port of modpapi/scripthook-vi).
    load_host_dlls(image.base(), image.info().size_of_image as u64, exe);
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(())
}

/// Exported C ABI registration hook for `hydra_bridge.asi` (linked via
/// `/EXPORT:victory_hydra_register_game` in `apps/victory/build.rs`).
#[cfg(windows)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_hydra_register_game(
    api: *const victory_gpu::hydra::HydraGameApi,
) -> i32 {
    // SAFETY: forwarded from C ABI caller (`hydra_bridge.asi`).
    unsafe { victory_gpu::hydra::register_game_api(api) }
}

/// `VICTORY_LOAD_DLLS=<path>;<path>` loads each host DLL and calls its
/// `victory_on_title_mapped(&TitleInfo)` export, if present. Failures are
/// logged and skipped; the title runs on (port of modpapi/scripthook-vi).
#[cfg(windows)]
fn load_host_dlls(base: usize, size: u64, exe: &Path) {
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct TitleInfo {
        struct_size: u32,
        version: u32,
        image_base: *mut core::ffi::c_void,
        image_size: u64,
        exe_path: *const u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut core::ffi::c_void;
        fn GetProcAddress(
            module: *mut core::ffi::c_void,
            name: *const u8,
        ) -> *mut core::ffi::c_void;
    }
    let Ok(list) = std::env::var("VICTORY_LOAD_DLLS") else {
        return;
    };
    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    let exe_w: &'static [u16] = Vec::leak(wide(exe.as_os_str()));
    for path in list.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let path_w = wide(std::ffi::OsStr::new(path));
        // SAFETY: NUL-terminated path; the module stays loaded for the run.
        let module = unsafe { LoadLibraryW(path_w.as_ptr()) };
        if module.is_null() {
            eprintln!(
                "VIctory: host dll {path}: not loaded ({})",
                std::io::Error::last_os_error()
            );
            continue;
        }
        // SAFETY: NUL-terminated name and a loaded module.
        let entry = unsafe { GetProcAddress(module, c"victory_on_title_mapped".as_ptr().cast()) };
        if entry.is_null() {
            eprintln!("VIctory: host dll {path}: loaded, no victory_on_title_mapped export");
            continue;
        }
        let info = TitleInfo {
            struct_size: size_of::<TitleInfo>() as u32,
            version: 1,
            image_base: base as *mut _,
            image_size: size,
            exe_path: exe_w.as_ptr(),
        };
        // SAFETY: documented C-ABI export signature; `info` outlives the call.
        let entry: unsafe extern "C" fn(*const TitleInfo) -> i32 =
            unsafe { std::mem::transmute(entry) };
        let rc = unsafe { entry(&info) };
        eprintln!("VIctory: host dll {path}: victory_on_title_mapped returned {rc}");
    }
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &victory_loader::LoadedImage, cfg: &victory_core::Config) {
    victory_loader::dump_stacks_on_schedule();
    victory_loader::profile_on_schedule(victory_hle::frame_phase);
    victory_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    timers(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `VICTORY_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("VICTORY_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    victory_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `VICTORY_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("VIctory: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `VICTORY_TIMER_LOG=1` logs the title's timers once a
/// second (`victory_loader::frame_rate`): its frame time and limiter flag,
/// and each timer's two times, step in seconds and in milliseconds. Whether
/// game time keeps to the wall clock at any frame rate is read from these.
#[cfg(all(windows, feature = "diagnostics"))]
fn timers(base: usize, size: usize) {
    use victory_loader::frame_rate::{FRAME_US, LIMITER_ON, TIMERS};
    if std::env::var("VICTORY_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    if TIMERS.iter().chain([&FRAME_US, &LIMITER_ON]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = TIMERS
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "VIctory: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(FRAME_US),
                u32_at(LIMITER_ON) & 0xff,
                victory_hle::frames_begun(),
                timers.join(" | ")
            );
        }
    });
}

/// Debugging aid: `VICTORY_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (Grand Theft Auto VI: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &victory_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !victory_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: victory_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: victory_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, victory_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, victory_loader::BindReport),
    ) -> Result<Option<usize>> {
        use victory_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = victory_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = victory_hle::HleResolver::new(self.host.clone());
                let old = victory_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = victory_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports and FidelityFX imports of DLLs loaded later too.
                let resolver = victory_hle::modules::bink::SkipMovies { inner: &resolver };
                let resolver = victory_hle::modules::fidelityfx::Interpose { inner: &resolver };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}
