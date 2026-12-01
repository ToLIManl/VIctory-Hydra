<p align="center">
  <img src="docs/banner.jpg" alt="VIctory-Hydra — Объединённый D3D12-рантайм, рекомпилятор шейдеров и движковые оптимизации" width="100%">
</p>

<h1 align="center">VIctory-Hydra</h1>

<p align="center">
  <b>Объединённый мультифорк Direct3D 12-рантайма, DXIL-рекомпилятора шейдеров и RAGE 9-оптимизаций на базе VIctory</b><br>
  Собираем лучшие наработки по производительности, стабильности, шейдерам и инструментам в одном протестированном рантайме под Windows x64.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Graphics-Direct3D%2012%20(Agility%201.620.2%20%2B%20SM%206.6)-76B900?style=flat-square" alt="D3D12">
  <img src="https://img.shields.io/badge/Stage-Stage%2016-ff2e7e?style=flat-square" alt="Stage 16">
  <img src="https://img.shields.io/badge/Language-Rust%20(MSVC)-orange?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square" alt="License">
</p>

<p align="center">
  <b>Язык:</b> <a href="README.md">English (README.md)</a> · <b>Русский</b>
</p>

---

> [!IMPORTANT]
> ### Важное обновление (Stage 16) — Полное устранение статтеров, новый GUI меню `F1`, управление как в GTA 5 и быстрые меню
> - **Убраны пролаги и статтеры при ходьбе/беге:** Устранены фризы компиляции PSO по 200–380 мс в геймплее (`VICTORY_COMPUTE_LIVE_WAIT_MS=12`, `VICTORY_SCREEN_LIVE_WAIT_MS=24`, `VICTORY_RASTER_WAIT_MS=4`), межпоточный дедлок borderless-окна на старте (`Hardware: Independent Flip` работает с 1-го кадра), переполнение Shared RAM / файла подкачки на 32 ГБ ПК (`-21%` page faults, `-810 МиБ` ОЗУ, `-601 МиБ` VRAM), цветные NaN/Inf-вспышки отражений, лишний прокси FSR 3 при выключенном Frame Gen и блокировки `port 6` (lock-free resting bitmap). Передвижение по миру теперь идёт плавно **без единого жёсткого статтера**.
> - **Честный текущий FPS (БЕЗ Frame Generation):** На эталонном ПК (**RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + HDD**, `1080p`, DLSS Performance, **Frame Generation ВЫКЛ**) реальный средний базовый фреймрейт составляет **`~17.5–18.5 FPS`** в плотных городских кварталах (`~45.5 мс` submit) и **`~20–22 FPS`** на открытых видах — честные нативные кадры без задержки ввода и артефактов генератора кадров.
> - **Полностью новое графическое меню `F1` + автоподбор под ПК (`★`):** Вместо старого текстового списка в стиле BIOS — перетаскиваемое мышкой современное окно с чекбоксами, ползунками, вертикальным скроллбаром (полностью работает без колёсика мыши), метками `[LIVE]` и `[RESTART]`, кнопками `[Apply]` и `[✕]` в правом верхнем углу и кнопкой **`[★ Default for your PC]`** (автоопределение NVIDIA / AMD / Intel, VRAM, ядер CPU и ОЗУ).
> - **Управление клавиатура + мышь как в GTA 5 + автозахват камеры + `victory-controls.txt`:** Исправлены бинды (`Space` = Прыжок, `Left Shift` = Бег, `Left Ctrl` = Присед/Стелс, `F` = Транспорт, `ЛКМ`/`ПКМ` = Стрельба/Прицел), камера мыши блокируется автоматически по клику в окне игры (`Esc` / `P` / `M` / `F1` освобождают курсор; закрытие `F1` на `Esc` больше не вызывает паузу игры), а переназначение любых клавиш и кнопок мыши сохраняется отдельно в git-ignored файл `victory-controls.txt`.
> - **Быстрое открытие Паузы (`Esc`) и Карты (`M`):** Добавлено 3.5-секундное ускорение подгрузки UI-шейдеров и текстур при нажатии `Esc` / `P` / `M` / `Tab`, фиксация коротких нажатий `Esc` между кадрами (ни одно нажатие больше не теряется) и нормальный приоритет потоков компиляции на HDD.

### Рекомендуемые настройки в меню `F1` («золотая середина» качества и FPS без Frame Gen)

> Совет: нажмите **`F1`** в игре, кликните **`★ Default for your PC`**, затем **`Apply`** (или один раз **`Apply & Restart`** для применения параметров `[RESTART]`).

| Настройка в `F1` | `< 8 ГБ VRAM` (Младшие ПК) | `8–12 ГБ VRAM` (RTX 2060–3060 / RX 6600–6700 / Arc) | `16 ГБ+ VRAM` (RTX 4070+ / RX 7800 XT+) | Режим |
| :--- | :---: | :---: | :---: | :---: |
| **Output Resolution** | `1280x720` или `1600x900` | **`1920x1080`** | `1920x1080` или `2560x1440` | `RESTART` |
| **DLSS Super Res** | `Performance` (`0.50`) | **`Performance` (`0.50`)** | `Balanced` (`0.58`) | `RESTART` |
| **DLSS Model Preset** | `E (DLSS 3 CNN)` | **`E (DLSS 3 CNN)`** *(быстрее на RTX 20/30)* | `K (DLSS 4)` *(RTX 40/50)* | `LIVE` |
| **Frame Generation** | **`OFF (1X)`** | **`OFF (1X)`** *(выше базовый FPS и 0 артефактов; можно менять на лету `1X↔2X`)* | `OFF (1X)` или `DLSS FG 2X` *(RTX 40+)* | **`LIVE`** |
| **NVIDIA Reflex** | `On + Boost` *(NVIDIA)* | **`On + Boost`** *(OFF на AMD/Intel)* | **`On + Boost`** *(NVIDIA)* | `LIVE` |
| **Variable Rate Shading** | `2x2` или `Soft (Tier2)` | **`Soft (Tier2)`** | `Soft (Tier2)` | `LIVE` |
| **RAGE9 Shadow Maps** | `Ultra-Low 1024px` (`2`) | **`Low 1280px` (`1`)** | `Opt 1536px` (`1536`) | `RESTART` |
| **RAGE9 World LOD Scale** | `Low (0.25 / 287m)` | **`Opt (0.35 / 382m)`** | `Opt (0.35)` или `Stock (0.50)` | `RESTART` |
| **RAGE9 Small-Obj Cull** | `Perf (3.0)` | **`Opt (2.0)`** | `Opt (2.0)` | `RESTART` |
| **RAGE9 Vehicle LOD Bias** | `Perf (+1.0)` | **`Opt (+0.5)`** | `Stock (0.0)` или `Opt (+0.5)` | `RESTART` |
| **Ambient Light / Reflect** | `Estimate 0.8` / `0.5 Cap` | **`Estimate 0.8` / `1.0 Cap`** | `Estimate 0.8` / `1.0 Cap` | `LIVE` |
| **GPU Texture Detile** | `ON` | **`ON`** | **`ON`** | `LIVE` |

---

## Что такое VIctory-Hydra?

**VIctory-Hydra** — это объединённая ветка поверх `cool_fox` / `VIctory`. Вместо того чтобы держать удачные патчи разбросанными по десяти несовместимым форкам, сюда переносятся ключевые улучшения по производительности, D3D12-рендереру, DXIL-компилятору и стабильности — **с обязательной A/B-проверкой на реальном железе (NVIDIA RTX + 6-ядерный CPU)**.

> **Ранний / экспериментальный статус — для полноценного прохождения ещё рано:** выход на **21.7–22.8 базовых FPS (`43–48+ FPS` с FSR 3 Frame Generation 2x)** в `1080p` на RTX 3060 + Ryzen 5 5600X (`p99 = 59.3 ms`, `-41.8%` draw calls) — важная веха, **но порт всё ещё экспериментальный и активно дорабатывается**. При массовой подгрузке текстур открытого мира FPS может временно проседать, а на части объектов ещё встречаются мелкие артефакты.

> **Юридическая политика и ассеты:** В репозитории **нет и не будет** файлов игры, бинарей, текстур, шейдеров, звука или скриншотов. Пользователь подключает собственный легальный дамп локально, а чистота репо автоматически проверяется через `cargo xtask policy` и `.githooks/pre-commit`. См. [docs/asset-policy.md](docs/asset-policy.md).

---

## Что нового (Stages 11 – 15)

Проверено вживую на **RTX 3060 12 GB + Ryzen 5 5600X** (`--release`, `1080p`, DLSS Performance `960x540 → 1920x1080`, FG OFF):

- **Stage 15 — проверенные патчи настроек RAGE 9, профайлер с именами шейдеров, фиксы стриминга и VRS:**
  - Шесть новых байт-проверяемых патчей в `CSettingsManager::ApplySettings` и применении теней (`game_scarlett_master.exe 1.0.2.1`; на другой сборке пишут `Differs` и пропускаются): `VICTORY_VOLUMETRIC_QUALITY`, `VICTORY_TREE_TESS`, `VICTORY_TREE_QUALITY`, `VICTORY_GRASS_SHADOWS`, `VICTORY_SHADOW_EXTRAS`, `VICTORY_TESS_LOW`. В `Play-VIctory.cmd` включены по умолчанию; значение `stock` / `0` оставляет настройку игры.
  - `VICTORY_GPU_PASS_PROF=<кадры>` теперь печатает настоящие имена шейдеров RAGE 9 в `GPU_TOP` и строку `GPU_BARRIERS` на каждый профилируемый кадр.
  - Исправлено: 2×2-мозаика от VRS после DLSS (VRS теперь только на непрозрачных 3D-проходах с записью глубины), мыло и медленный стриминг текстур, три потерянных Wave64 compute-шейдера (тёмные тайлы зонтов, шов перил, чёрная вода каналов), DLSS Performance не менял render scale FidelityFX (теперь честные `960x540`).
  - Исправлена регрессия CPU: покадровые UAV-барьеры по буферам (1368 поисков теней за кадр) теперь opt-in (`VICTORY_SCOPED_BUF_BARRIERS=1`, `VICTORY_SCOPED_INDIRECT_UAV=1`).
  - Замеры на эталонной системе (вид на залив, 3.9–4.7k draws/кадр, FG OFF): `GPU_PASS_PROF` `37.6 → 33.6 мс`, CPU `preparing` `37–44 → 19–25 мс`, базовый FPS `16–17 → 17.4–20.3`. В плотных кварталах (5.3–5.5k draws) базовый FPS всё ещё около `15.6–15.9`. Ваши цифры зависят от GPU, CPU, диска и сцены.
- **Stage 14 — Байт-верифицированные ручки движка RAGE 9 (LOD/Cull) + элизия WAW-барьеров `split_lds`:**
  - Отреверсена `CSettingsManager::ApplySettings` (`+0x22434a0`) и выведены 3 новые ручки RAGE 9 в дополнение к `VICTORY_LOW_SHADOWS` (`1280px`) и `VICTORY_LOW_VOLUMETRIC`: **`VICTORY_LOD_SCALE`** (`0.35` → `382.5 м` против стока `525 м`), **`VICTORY_SMALL_CULL`** (`2.5`) и **`VICTORY_VEHICLE_LOD_BIAS`** (`0.5`) — всё управляемо прямо из меню **`F1`**.
  - Число вызовов отрисовки в мире снижено на **−34.3%** (`4 069 → 2 674 avg_draws`), суммарное GPU-время `GPU_PASS_PROF` упало с `52–59 ms` до `27.2–39.2 ms` без заметной потери качества картинки (подтверждено проверкой PNG-скриншотов).
  - В `victory-shader` (`lds.rs` / `bitcode.rs` под `opt::BARRIERS`, `VICTORY_SHADER_OPT=4031`) добавлена математически строгая элизия лишних meeting-барьеров для непересекающихся записей/атомиков (**`DisjointConst`** и **`DisjointStride`** с проверкой отсутствия `u32`-переполнения), подтверждённая бит-в-бит на RTX 3060 Wave32 и WARP (`-67%` барьеров на константных атомиках, `-60%` на stride-12 записях).
- **Stages 12 – 13 — Enhanced Barriers, хостовый VRS Tier 2, Tiled SH GI и GPU-профайлер проходов:**
  - Нативные D3D12 **Enhanced Barriers** (`VICTORY_ENHANCED_BARRIERS=1`), хостовый **Variable Rate Shading Tier 2** (`VICTORY_VRS=soft`), тайловый LDS **Ambient SH GI** (`0.21–0.24 ms`), пропуск пустых BVH-бинов и по-проходный аппаратный профайлер GPU (`VICTORY_GPU_PASS_PROF=60`).
  - **NVIDIA DLSS Super Resolution (`Balanced` + Preset `E` CNN)** + **AMD FSR 3 Frame Generation 2x** (HUD-less, работает на RTX 20/30/40/50 и AMD/Intel), **батчевый GPU-детайлер** (`VICTORY_GPU_DETILE=1`), **Lean Compares** (`VICTORY_CARD_COMPARE_EVERY=8`), `VICTORY_MODS_DIR`, `VICTORY_LOAD_DLLS` и **Hydra Control** (`\\.\pipe\victory_hydra` + `tools/hydra_ctl.py`).

### Замеры прогресса (`Stage 12 → Stage 14 Max-FPS`, RTX 3060 12 GB + Ryzen 5 5600X, 1080p FG OFF)

| Показатель | Stage 12 (`--release`) | Stage 13 (`--release`) | **Stage 14 Max-FPS (`--release`)** |
| :--- | :---: | :---: | :---: |
| **Медианный базовый FPS (1080p, FG OFF)** | `16.21 FPS` | `17.41 FPS` | **`21.67 FPS`** (пик `22.8 FPS`, `+33.7%`) |
| **Средний базовый FPS (1080p, FG OFF)** | `15.52 FPS` | `17.49 FPS` | **`21.54 FPS`** (`+38.8%`) |
| **Среднее время кадра** | `64.4 ms` | `57.2 ms` | **`46.4 ms`** (`-18.0 ms`) |
| **99-й перцентиль (`p99_ms`)** | `110.8 ms` | `75.3 ms` | **`59.3 ms`** (`-51.5 ms`) |
| **Среднее число draw calls / кадр** | `3 409` | `4 069` | **`2 369`** (`-41.8%` к S13) |
| **Выходной FPS в 1080p с FSR 3 FG 2x** | `~32 FPS` | `~35 FPS` | **`~43–48 FPS`** |

---

## Текущий прогресс и тестовый ПК

> Самооценка по открытой методике [PortWatch VI](https://portwatch-vi.xyz/) (`50` базовых баллов за вехи `База → Играбельно` + `17.5` Сюжет + `12.5` Рендеринг + `10` Производительность + `10` Стабильность). `VIctory-Hydra` — экспериментальная ветка (не подана в официальный рейтинг PortWatch).

<p align="center">
  <img src="docs/progress-ru.svg" alt="Трекер прогресса VIctory-Hydra в стиле PortWatch VI — 87.1%" width="100%">
</p>

### Прогресс по подсистемам (локальные замеры)
| Категория | Баллы | Текущее состояние |
| :--- | :--- | :--- |
| **Вехи (`0–50%`)** | `50.0 / 50.0 б.` (`100%`) | `База` ● `Запуск .exe` ● `1-й кадр` ● `Меню` ● `В мире` ● `Играбельно` *(ранний/экспериментальный)* |
| **Сюжет (`17.5 б.`)** | `6.1 / 17.5 б.` (`35%`) | Пролог пройден, открытый мир и HUD работают (для полноценного прохождения ещё рано) |
| **Рендеринг (`12.5 б.`)** | `11.8 / 12.5 б.` (`94%`) | Патчи RAGE 9 Stage 15, Enhanced Barriers, Scoped Sync, VRS Tier 2, Tiled SH GI, DXIL `4031`, DLSS Perf + FSR 3 FG 2x (0% потерь качества) |
| **Производительность (`10.0 б.`)** | `9.5 / 10.0 б.` (`95%`) | **Волны 1–2B (`+34.6%` W1 + `+14.0%` W2B в езде → `16.3 ср / 17.1 пик`, `−21.9%` prep)**, `bcpack-v2` **`−55%` загрузки мира (`212 с`)**, живой **NVIDIA Reflex (`On+Boost`)**, `UAV_POOL`, `VICTORY_TEARING`, `GPU_RO_SKIP`, `#666`, `QueueMarks`, `TEXSPK=8`, `PASSES_HOT=1` |
| **Стабильность (`10.0 б.`)** | `9.7 / 10.0 б.` (`97%`) | OOM-стража `compilemem`/`memguard`/`fetchmem`, VRAM/Shared стража `CARD_PRESSURE`/`ROOM_REAL`/`FIRST_UPLOAD_MB=128`/`SHARED_PRESSURE`, staggered `ALLOCATOR_TRIM` на `≤18 GB RAM`, `CARD_AWAKE=0` (0 TDR), `Flight` дедуп, `25/25` W2B + `65/65` descriptor тестов |
| **Итого** | **`87.1%`** | **Stage 15 + Waves 1/2A/2B — Активная разработка** |

### Конфигурация тестового ПК
| Компонент | Характеристики |
| :--- | :--- |
| **ОС** | Windows 11 x64 (сборка `22621`) |
| **Процессор** | AMD Ryzen 5 5600X (6 ядер / 12 потоков, Zen 3) |
| **Видеокарта** | NVIDIA GeForce RTX 3060 12 GB (`ID3D12Device13`, D3D12 Agility SDK `1.620.2`, локальный бюджет ~11 345 MiB VRAM) |
| **ОЗУ** | 32 GB DDR4 |
| **Накопители** | HDD под дамп игры · SSD под кэш шейдеров и пайплайнов (`%LOCALAPPDATA%\VIctory\cache-pareto`) |

---

## Установка и зависимости (полностью перепроверено)

### Требования к ПК
- **ОС:** Windows 10 (`19041+`) / Windows 11 x64
- **Процессор:** x86-64 с поддержкой AVX2 (рекомендуется 6+ ядер)
- **Видеокарта:** Direct3D 12 GPU с Shader Model 6.6 и Mesh Shaders (NVIDIA RTX 20/30/40/50 или AMD RX 6000/7000/9000; от 8 GB VRAM, для 4 GB есть отдельный пресет) + свежий драйвер GPU (NVIDIA `566+` / AMD Adrenalin)
- **ОЗУ:** рекомендуется 32 GB (на **16 GB RAM** обязательно задайте файл подкачки `32–48 GB` на SSD, чтобы избежать фризов; авто-тюнинг и очистка RAM-пулов при нехватке памяти уже встроены)
- **Свободное место на диске (замерено на реальном кэше):**
  - **~10 GB свободно** на **SSD** под кэш шейдеров и пайплайнов (`VICTORY_CACHE_DIR`: `~6.5 GB` шейдеров + `~1.6 GB` библиотека пайплайнов + `~1.5 GB` запас при сохранении).
  - **До 8 GB свободно** на том же **SSD** под **кэш распакованных BCPack-текстур** (`<VICTORY_CACHE_DIR>\bcpack-cache`, кольцевой буфер `VICTORY_BCPACK_CACHE_MB=8192` — убирает чтение с HDD, zlib и CPU-декод BCPack при повторных подгрузках, пишется в фоне без потери FPS и автоматически оставляет минимум `2 GB` свободными на диске). `Setup-VIctory.cmd` настраивает это сам: если игра уже на SSD — ставит кэш на тот же SSD без вопросов; если на HDD — спрашивает, использовать ли SSD для ускорения текстур и шейдеров.
  - **~0.5–2 GB свободно** на диске `C:` под сохранения (`%LOCALAPPDATA%\victory\data`).
  - **~4–6 GB дополнительно**, если собираете из исходников (`target\`); **0 GB**, если берёте готовый `victory.exe` из GitHub Releases.
- **Файлы игры:** собственный легальный дамп Xbox Series (`game_scarlett_master.exe` и `.rpf` **вне папки репозитория**)

### Всё, что нужно пользователю (скачивается и проверяется автоматически)

| Компонент | Обязательно? | Официальный источник | Куда ставится (git-ignored) | Скрипт |
| :--- | :---: | :--- | :--- | :--- |
| **DirectX 12 Agility SDK `1.620.2` (x64)** (`D3D12Core.dll`, ~4.7 МБ) | **ДА** *(иначе `0x887E0003`)* | `api.nuget.org` (`Microsoft.Direct3D.D3D12` `1.620.2`, стабильная) | `D3D12\D3D12Core.dll` + копия рядом с `victory.exe` | `.\Get-Agility-SDK.cmd` |
| **Visual C++ 2015–2022 Redistributable (x64)** | **ДА** | [aka.ms/vs/17/release/vc_redist.x64.exe](https://aka.ms/vs/17/release/vc_redist.x64.exe) | Windows `System32` | `winget` / `Setup-VIctory.cmd -InstallBuildTools` |
| **Rustup + VS 2022 C++ Build Tools + Windows SDK** | **ДА** *(для сборки из исходников)* | [rustup.rs](https://rustup.rs/) + Microsoft `winget` | Системный тулчейн | `Setup-VIctory.cmd -InstallBuildTools` |
| **NVIDIA Streamline / DLSS SDK `v2.14.16`** (~70 МБ) | Опционально *(RTX DLSS + Reflex)* | `github.com/NVIDIA-RTX/Streamline` | `nvidia-sdk\Streamline\bin\x64\*.dll` | `.\Get-NVIDIA-DLSS.cmd` |
| **AMD FidelityFX SDK `v2.4.0`** (~30 МБ) | Опционально *(FSR 3 Frame Gen 2x на RTX/AMD/Intel)* | `github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK` | `amd-sdk\FidelityFX\bin\*.dll` | `.\Get-AMD-FidelityFX.cmd` |

> **Важно про Agility SDK:** бинарник `victory.exe` экспортирует `D3D12SDKVersion = 620` и `D3D12SDKPath = ".\D3D12\"`. Нужна именно стабильная **`1.620.2` (x64)** — старые версии (`1.614`–`1.619`), неверная архитектура или `1.7xx-preview` без режима разработчика выдадут **`0x887E0003`**. Скрипты `Setup-VIctory.cmd` и `Get-Agility-SDK.cmd` сами скачивают и проверяют точную версию `1.620.2`.

### Способ 1: Установка в один клик (рекомендуется)

```powershell
git clone https://github.com/ToLIManl/VIctory-Hydra.git
cd VIctory-Hydra

# Проверяет VC++/Git/Rust/MSVC, качает Agility SDK 1.620.2 + NVIDIA DLSS + AMD FSR 3 FG,
# собирает target\release\victory.exe, кладёт D3D12Core.dll и запускает `victory.exe probe`:
.\Setup-VIctory.cmd
```

Если система чистая и ещё нет Rust / Git / Visual Studio C++ Build Tools — запустите с флагом `-InstallBuildTools` (установит недостающее через `winget`):

```powershell
.\Setup-VIctory.cmd -InstallBuildTools
```

Полезные флаги `Setup-VIctory.cmd`:
- `-SkipNvidia` — пропустить скачивание NVIDIA Streamline/DLSS (например, на AMD/Intel GPU)
- `-SkipAmd` — пропустить скачивание AMD FidelityFX FSR 3 FG
- `-Diag` — дополнительно собрать диагностическую сборку (`target\diag\victory.exe`) для реплея кадра и `GPU_PASS_PROF`
- `-SkipBuild` — только скачать/проверить все SDK DLL и прогнать `probe`

### Способ 2: Пошаговая ручная установка

```powershell
# 1. Поставить системные зависимости для сборки (если ещё не стоят):
winget install Microsoft.VCRedist.2015+.x64
winget install Git.Git
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"

# 2. Склонировать репо и скачать нужные рантайм-SDK:
git clone https://github.com/ToLIManl/VIctory-Hydra.git
cd VIctory-Hydra
.\Get-Agility-SDK.cmd       # ОБЯЗАТЕЛЬНО: DirectX 12 Agility SDK 1.620.2 (x64)
.\Get-NVIDIA-DLSS.cmd       # Опционально: NVIDIA Streamline/DLSS (для RTX)
.\Get-AMD-FidelityFX.cmd    # Опционально: AMD FSR 3 Frame Generation 2x (RTX/AMD/Intel)

# 3. Собрать Release и разложить D3D12Core.dll рядом с exe:
cargo build --release --locked -p victory
.\Get-Agility-SDK.cmd

# 4. Проверить живой D3D12 Agility SDK 1.620.2 + ID3D12Device13 на видеокарте:
.\target\release\victory.exe probe
```

---

## Запуск и прогрев шейдеров

### 1. Установка одним кликом (скачивает всё нужное)

```powershell
.\Setup-VIctory.cmd                    # Agility SDK, NVIDIA DLSS (Streamline), AMD FSR 3 FG, release-сборка, probe
.\Setup-VIctory.cmd -InstallBuildTools # заодно ставит недостающие Git / Rust / MSVC Build Tools через winget
```

Нет Rust? Скачайте готовый `victory.exe` из [релиза Stage 15](https://github.com/ToLIManl/VIctory-Hydra/releases/tag/stage15) (SHA-256 в `SHA256SUMS.txt`), положите рядом с `Play-VIctory.cmd` и запустите `.\Setup-VIctory.cmd -SkipBuild`.

### 2. Указать путь к дампу игры

Задайте переменную `VICTORY_GAME_DIR` (папка с `game_scarlett_master.exe`), либо положите репозиторий рядом с папкой `..\Game\`:

```powershell
$env:VICTORY_GAME_DIR = "D:\Games\MyDump"
```

Либо скопируйте `victory.example.toml` в `victory.toml` (игнорируется git) и укажите `game_dir`. Свои постоянные `set VICTORY_*=...` храните в файле `victory.user.cmd` (тоже игнорируется git; автоматически подгружается в начале `Play-VIctory.cmd` и `Play-VIctory-4GB.cmd`).

### 2б. Обновление без сброса настроек

Запустите **`.\Update-VIctory.cmd`** (или просто двойным кликом):
- Сохраняет `victory.toml`, `victory-settings.txt` (настройки из меню `F1`) и `victory.user.cmd`, а если вы правили `victory.example.toml` напрямую — автоматически перенесёт путь в `victory.toml`.
- Безопасно прячет и возвращает ручные правки файлов перед `git pull` и сам пересобирает `victory.exe` (`cargo build --release`).

### 3. Запуск

```powershell
# Пресет Stage 15 (как на эталонной системе): 1080p, DLSS Performance (Preset E) + FSR 3 FG 2x после загрузки SDK,
# Enhanced Barriers, Scoped Sync, VRS soft, освещённая вода, DXIL 4031, патчи RAGE 9 (LOD, cull, деревья,
# объёмный свет, тени) и живое меню F1. Любое значение можно переопределить: задайте VICTORY_* до запуска.
.\Play-VIctory.cmd

# Пресет для видеокарт с 4 GB VRAM:
.\Play-VIctory-4GB.cmd
```

Полезные переменные (необязательно, задавать до запуска):

| Переменная | По умолчанию | Что делает |
| :--- | :---: | :--- |
| `VICTORY_LOD_SCALE` | `0.25` | Дальность LOD мира (`stock` = `0.50` игры) |
| `VICTORY_SMALL_CULL` | `4.5` | Отсечение мелких дальних объектов |
| `VICTORY_TREE_QUALITY` | `med` | `low` / `med` / `high` / `ultra` |
| `VICTORY_VOLUMETRIC_QUALITY` | `0` | Качество тумана и объёмного света |
| `VICTORY_VRS` | `soft` | `0` выключает VRS |
| `VICTORY_WATER_LIGHT` | `1` | `0` пропускает проход освещения воды (~0.3 мс, вода темнеет) |
| `VICTORY_GPU_PASS_PROF` | выкл. | например `60` — тайминги шейдеров GPU с именами RAGE 9 |

**Автонастройка под железо.** При старте `Play-VIctory.cmd` запускает `scripts\autotune.ps1` и подставляет (только если вы сами не задали): потоки CPU по числу логических ядер, воркеры стриминга по типу диска с игрой (HDD или SSD) и долю резидентных текстур по VRAM NVIDIA. На эталонной системе (12 потоков, HDD, 12 GB) это даёт ровно измеренные настройки. Остальные уровни (больше или меньше ядер, SSD, 8 GB) — экстраполяция и **не измерены**. Отключить: `set VICTORY_AUTOTUNE=0`; ваши собственные `VICTORY_*` всегда главнее. На более быстром ПК базовый FPS должен быть выше, в основном за счёт большего числа CPU-воркеров и быстрого диска.

Профиль настраивался на RTX 3060 12 GB + Ryzen 5 5600X (6 ядер) + HDD. Для карт с 8 GB используйте `Play-VIctory-4GB.cmd`, на слабых GPU снижайте `VICTORY_OUTPUT` или `VICTORY_DLSS_MODE`.

Нажмите **`F1`** прямо в игре, чтобы настроить GI, отражения, тени (`1536` / `1280` / `1024`), дальность LOD, отсечение мелких объектов, LOD машин, режим/пресет DLSS, FSR 3 Frame Gen и чувствительность мыши. Меню `F1` управляется как с клавиатуры, так и мышкой (наведение, ЛКМ / `<` / ПКМ для смены значений, колесо для прокрутки). Стандартное управление ПК-клавиатурой и мышкой (`VICTORY_KBM_GTA=1`) включено по умолчанию (`WASD`, обзор мышью, `ЛКМ`/`ПКМ`, `Space`, `Shift`, `F`, `Q`, `Ctrl`, `R`, `Tab`, `~`/`F2` — захват курсора) и работает совместно с физическими XInput-геймпадами.

### 4. Прогрев шейдеров и пайплайнов (рекомендуется после обновлений)

```powershell
.\Warm-Shaders.cmd
```

**Если `Warm-Shaders.cmd` пишет `0 pipelines known`**, запустите игру один раз через `Play-VIctory.cmd` (теперь `VICTORY_PIPELINE_BOOK=1` включён автоматически), загрузитесь в мир, выйдите и снова запустите `.\Warm-Shaders.cmd` (или `.\Warm-Shaders.cmd --again`). **Если `Play-VIctory.cmd` ничего не делает по двойному клику**, скопируйте `victory.example.toml` в `victory.toml` и укажите `game_dir` на папку с `game_scarlett_master.exe` — `Play-VIctory.cmd` теперь сам читает `victory.toml` и ставит паузу при ошибке. **Волосы / лысые персонажи:** шейдеры прядей RAGE 9 (`VICTORY_HAIR=1`) теперь включены по умолчанию (отключаются в `F1` через `HAIR STRANDS`); если обновляетесь через `git pull`, обязательно перезапустите `.\Setup-VIctory.cmd` (или `cargo build --release -p victory`), чтобы пересобрать бинарник.

Запускает `victory warm --used --jobs 6` с теми же флагами `VICTORY_SHADER_OPT=4031` и `VICTORY_LDS_ANALYZE=1`, что и `Play-VIctory.cmd`. Прогресс сохраняется в `warm-done.txt`, можно прервать (`Ctrl+C`) и продолжить с того же места.

---

## Бенчмарки и обновление репозитория

```powershell
# Автобенчмарк 22 секунды в игровом мире (Release)
.\tools\bench-gta6.ps1 -Mode live -WorldS 22 -Tag baseline

# Диагностический прогон со скриншотами и GPU-таймингами проходов
.\tools\bench-gta6.ps1 -Mode live -Diag -Screenshot -Tag diag1 -ExtraEnv "VICTORY_GPU_PASS_PROF=60"

# Живой A/B-тест любого флага в одном запуске
.\tools\bench-gta6.ps1 -Mode ab -PhaseS 10 -AbSwitches "VICTORY_VRS=off,VICTORY_VRS=soft" -Tag ab-vrs

# Запись и 5-секундный оффлайн-реплей одного кадра
.\tools\bench-gta6.ps1 -Mode record -Tag cap1
.\tools\bench-gta6.ps1 -Mode replay
```

Проверка политики ассетов и безопасный коммит изменений (с защитой от утечки локальных путей):

```powershell
cargo xtask install-hooks
cargo xtask policy
.\tools\push-update.ps1 -Message "Stage 14: краткое описание" -Push
```

---

## Благодарности и исходные проекты

Проект объединяет наработки сообщества VIctory / PortWatch:

- **[VIctory](https://github.com/Marvisak/VIctory)** (Marvisak и контрибьюторы) — оригинальный загрузчик, HLE-сервисы, D3D12-бэкенд и рекомпилятор шейдеров.
- **cool_fox / CGBJ** (codec-d и DoubleGhosty) — Pareto-резидентность памяти и базовая стабильность на NVIDIA.
- **Neptune_VI** — улучшения нижнего уровня шейдеров (`one_mode_per_register`, `whole_sections`, обход NVIDIA LDS atomics, отражённый свет, коалесцинг страниц и реплей).
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)** — `VICTORY_THIN`, асинхронный сабмит, relay/landing-пайплайн, рекордер/реплей кадра и диагностика.
- **AvatarManz (`VIctory-7900XTX`)** — многопоточная запись команд, разблокировка фреймрейта и порты рендерера.
- **Vice-Tay**, **Kelvaroq**, **[DexNom/VIctory](https://github.com/DexNom/VIctory)**, **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**, **[myokex/victory-amd](https://github.com/myokex/victory-amd)**, **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**, **Geckomacabre**, **cxy0072019-sketch**, **romainhedouin**.

---

## Лицензия

**GPL-3.0-or-later**, как и оригинальный VIctory. Подробности в [LICENSE](LICENSE) и [docs/asset-policy.md](docs/asset-policy.md).
