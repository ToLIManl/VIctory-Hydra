<p align="center">
  <img src="docs/banner.jpg" alt="VIctory-Hydra — Unified D3D12 Runtime, Shader Recompiler &amp; Engine Toolkit" width="100%">
</p>

<h1 align="center">VIctory-Hydra v2.1 (Stage 18)</h1>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Graphics-Direct3D%2012%20(Agility%201.620.2%20%2B%20SM%206.6)-76B900?style=flat-square" alt="D3D12">
  <img src="https://img.shields.io/badge/Release-v2.1%20(Stage%2018)-ff2e7e?style=flat-square" alt="Stage 18">
  <img src="https://img.shields.io/badge/%D0%97%D0%B0%D0%B3%D1%80%D1%83%D0%B7%D0%BA%D0%B0-~30%D1%81_%D0%BF%D1%80%D0%BE%D0%B3%D1%80%D0%B5%D1%82_%7C_%E2%89%A41%D0%BC_%D1%85%D0%BE%D0%BB%D0%BE%D0%B4%D0%BD%D0%B0%D1%8F-00c853?style=flat-square" alt="Fast Boot">
  <img src="https://img.shields.io/badge/Language-Rust%20(MSVC%20Thin--LTO)-orange?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square" alt="License">
</p>

<p align="center">
  <b>Язык:</b> <a href="README.md">English</a> · <b>Русский</b> · <a href="CHANGELOG.md">📜 Полный лог разработки</a>
</p>

<p align="center">
  <img src="docs/progress-ru.svg" alt="Трекер прогресса VIctory-Hydra v2.1 Stage 18" width="100%">
</p>

<p align="center">
  <a href="#quick-start"><img src="https://img.shields.io/badge/%E2%9A%A1_Quick_Start-%D0%9A_%D1%83%D1%81%D1%82%D0%B0%D0%BD%D0%BE%D0%B2%D0%BA%D0%B5-ff2e7e?style=for-the-badge" alt="Quick Start"></a>
  &nbsp;
  <a href="https://github.com/ToLIManl/VIctory-Hydra/releases/latest"><img src="https://img.shields.io/badge/%E2%AC%87%EF%B8%8F_%D0%A1%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C-v2.1_Stage_18_ZIP-00d2ff?style=for-the-badge" alt="Скачать v2.1 ZIP"></a>
  &nbsp;
  <a href="#frame-generation"><img src="https://img.shields.io/badge/%F0%9F%8E%9E_Frame_Gen-DLSS_%2B_FSR_3-ff9f43?style=for-the-badge" alt="Frame Generation"></a>
  &nbsp;
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/%F0%9F%93%9C_%D0%98%D1%81%D1%82%D0%BE%D1%80%D0%B8%D1%8F-%D0%92%D1%81%D0%B5_%D1%8D%D1%82%D0%B0%D0%BF%D1%8B-00b894?style=for-the-badge" alt="История разработки"></a>
  &nbsp;
  <a href="#credits"><img src="https://img.shields.io/badge/%F0%9F%99%8F_Credits-%D0%91%D0%BB%D0%B0%D0%B3%D0%BE%D0%B4%D0%B0%D1%80%D0%BD%D0%BE%D1%81%D1%82%D0%B8-6c5ce7?style=for-the-badge" alt="Credits"></a>
</p>

---

# 🚀 КРУПНОЕ ОБНОВЛЕНИЕ — VIctory-Hydra v2.1 (Stage 18: Загрузка за 30с и разделение RAM/VRAM)

> [!IMPORTANT]
> ### ⚡ САМАЯ БЫСТРАЯ ЗАГРУЗКА СРАЗУ В 3D-МИР
> - **~30 секунд с прогревом / максимум 1 минута без прогрева** — от запуска `Play-VIctory.cmd` ты уже в **полноценном 3D-мире и управляешь персонажем** (даже если игра на обычном жёстком диске HDD)!
> - **Ноль «заморозок» прогрузки мира при езде** благодаря **20 ГБ SSD-кэшу стриминга**, 4 параллельным воркерам декодирования и новой архитектуре **разделения памяти RAM/VRAM (Levels 1–3)**.

### 🔥 Что нового в v2.1 (Stage 18)

1. **⚡ Мгновенная загрузка (~30с с прогревом / ≤ 1 мин без прогрева) и езда без фризов**
   - SSD-кэш потоковой загрузки BCPack/ZLIB расширен до **20 ГБ (`VICTORY_BCPACK_CACHE_MB=20480`)** с нулём вытеснений + **4 параллельных воркера декодирования** (`VICTORY_DSTORAGE_WORKERS=4`) с авто-сериализацией обращений к HDD (`VICTORY_DSTORAGE_HDD_SERIALIZE`).
   - Ускоренная загрузка кэша шейдеров и пайплайнов (`shader_cache.rs` + `Warm-Shaders.cmd`).

2. **🧠 Архитектура разделения памяти RAM/VRAM (Levels 1 + 2A + 2B + 3)**
   - **Level 1 (VRAM-first + разреженные CPU-зеркала):** горячие буферы сразу размещаются в быстрой GDDR6 (`3,200 MiB` / `84%` на 12 ГБ картах) с автоматической **20-секундной ротацией неактивных VRAM-окон**, а read-only CPU-зеркала (`VICTORY_CARD_CPU_HEAP=1`, `VICTORY_VRAM_ONLY_MIRRORS=1`) сбрасываются в **`0 МБ` ОЗУ** (`MEM_DECOMMIT`) после отправки на GPU и очищаются через 10с простоя. **`WDDM Shared` упал с `7,484 MB` до `~2,264–2,763 MB` (−5 ГБ!)**.
   - **Level 2A (Освобождение ОЗУ из-под текстур):** устоявшиеся в VRAM полноразмерные текстуры BC1–BC7 отдают свои дублирующиеся физические страницы ОЗУ обратно Windows через `DiscardVirtualMemory` (`VICTORY_VRAM_DISCARD_TEXTURES=1`) после полной 576-кадровой проверки стабильности.
   - **Level 2B (Zero-copy переполнение):** при нехватке локальной VRAM переполнение подключается напрямую через `OpenExistingHeapFromAddress1` (`VICTORY_INPLACE_VIEWS=1`) без лишнего копирования.
   - **Level 3A и 3B (Правки на уровне движка RAGE 9):** честный учёт только памяти игры в `XMemGetWorkingSetStatistics` / `GlobalMemoryStatusEx` (`VICTORY_TITLE_MEMORY_REAL=1` — убрана ошибка с `26+ ГБ` хост-памяти и переполнением внутри RAGE 9), а также проверенный патч физического стриминг-пула Series X/S (`VICTORY_STREAM_POOL_MB` по `+0x24796bc` — на 32 ГБ ПК остаётся полный пул `6,236 MiB`, на 16 ГБ ПК можно задать `4608 MiB` без снижения графики!).

3. **🎨 Глобальный фикс текстур и очереди ремапов**
   - **`REMAP_LIMIT` увеличен в 8 раз (`32,768 → 262,144`)** — потери событий обновления текстур упали в **7.6×** (`541K → 71K`), хвост очереди снизился до **`0 due (0 кадров ожидания)`**.
   - Устранено голодание текстур при включённом **FSR 3 Frame Generation (`80%` лимит VRAM)** (`no_room = 0`, `host_memory_pressure = 0`) и сохранён полный цикл `RECHECK_FRAMES`, чтобы дороги и знаки с HDD больше не залипали в мыле.

4. **⚡ Умный Авто-Тюнинг под любое железо, Авто-Обновление и Wave A**
   - **🧠 Авто-подбор золотой середины (`Auto-Tune.ps1` + `user-overrides.txt`):** при запуске `Play-VIctory.cmd` сам определяет твою **видеокарту, точный объём VRAM, потоки ЦП, объём ОЗУ и тип диска игры (HDD или SSD)** и автоматически выставляет оптимальные лимиты под твой ПК (8 / 12 / 16–24 ГБ VRAM, 16 / 24 / 32+ ГБ RAM, DLSS FG для RTX 40/50 или FSR 3 FG для RTX 20/30, 20 ГБ SSD-кэш для HDD). Любой параметр можно легко поменять в `user-overrides.txt` (сохраняется при обновлении).
   - **🔔 Уведомление об обновлении на экране загрузки + `Update-VIctory.cmd`:** фоновая проверка свежих релизов на GitHub (0 мс к старту) — если выйдет более новая версия, на экране загрузки появится напоминание (в самом 3D-мире оно автоматически скрывается!), а обновить всё в 1 клик можно через `Update-VIctory.cmd`.
   - Wave32 paired-lanes (`VICTORY_PAIRED_LANES=1`), lock-free `take_blocks` (`VICTORY_EXP_TAKE_BLOCKS=1`), ускорения `fence`/`watch`/`uav_pool` — при **100% оригинальном качестве графики Series X**.

### 📊 Измеренные результаты (RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + HDD)

| Метрика | Было (v2.0 сток памяти) | Стало (v2.1 Stage 18) | Улучшение |
| :--- | :---: | :---: | :---: |
| **Загрузка в 3D-мир** | `~2–4+ мин` | **`~30 с` (прогрев) / `≤ 1 мин` (холодная)** | **Рекордная скорость старта** |
| **WDDM Shared RAM (утечка по PCIe)** | `7,484 MB` | **`2,264–2,763 MB`** | **−4.7..−5.2 ГБ экономии** |
| **VRAM под FSR Frame Gen** | `9,110+ MB` (`no_room` 38×) | **`8,220–8,480 MB` (`no_room = 0`)** | **Ноль остановок очереди текстур** |
| **Хвост очереди текстур** | `189 due (221 кадр)` | **`0 due (0 кадров)`** | **В 7.6× меньше потерь истории** |
| **Заморозки прогрузки при езде (HDD)** | Частые паузы по 2–5 с | **`0` заморозок** | **Плавная езда без остановок** |
| **FPS в игре (натив / FSR 3 FG 2×)** | `13.6 FPS` мед. | **`15.8–22.2 FPS` / `32–44 FPS`** | **Стабильнее и быстрее** |

---

### 🔥 Базовые возможности (из v2.0)

- **🎛 Живое `F1`-меню Hydra** — переключение без перезапуска: **DLSS**, **AMD FSR 3 Frame Generation (1× ↔ 2×)**, **Reflex**, **VRS**, **Ambient / Specular / Chroma Scrub**, **чувствительность мыши (`0.2..3.0`)** и **Invert Y**.
- **🎨 Пресеты графики + `[ UNDO PRESET ]`** — вкладка (`LOW / MEDIUM / HIGH / ULTRA`) с мгновенным откатом в один клик.
- **🖱 Нативная мышь и Raw Keyboard Input** — мгновенный захват/отпускание курсора по `F1` (`VICTORY_NATIVE_MOUSE=1`), исправленная сенса и −0.4 ядра ЦП.
- **💾 Стриминг без фризов на HDD + 20 ГБ SSD-кэш** — авто-сериализация HDD + 4 воркера декодирования + `Warm-Shaders.cmd`.

<details>
<summary><b>🔧 Подробный технический список флагов и архитектуры (Stages 17–18)</b></summary>

- **Разделение RAM/VRAM (Levels 1–3):** `VICTORY_CARD_CPU_HEAP=1`, `VICTORY_VRAM_ONLY_MIRRORS=1`, `VICTORY_VRAM_DISCARD_TEXTURES=1`, `VICTORY_INPLACE=1`, `VICTORY_TITLE_MEMORY_REAL=1`, `VICTORY_STREAM_POOL_MB=0` (или `4608` для 16 ГБ ОЗУ), `REMAP_LIMIT=262144`, `card_windows_idle_ms=20000`, `reclaim_idle_mirrors(10000)`.
- **Экспериментальные `[EXP]`-флаги:** `VICTORY_EXP_SECTION_MB=16`, `VICTORY_EXP_TITLE_SUBMIT_MERGE=1` (`+0x248211b`), `VICTORY_EXP_GPU_ONLY=1`, `VICTORY_EXP_DIGEST_AES=1` (AES-NI), `VICTORY_EXP_AMBIENT_CLEAN=1`, `VICTORY_EXP_TAKE_BLOCKS=1`, `VICTORY_PAIRED_LANES=1`.
- **Горячий путь ЦП и GPU:** 2-уровневый битмап `Slots`, 4-way TLS-кэш `PLACED_SHAPE_CACHE`, `VICTORY_BVH_MISS=1`, `VICTORY_STORE_BESIDE=1`, `VICTORY_NAN_SCRUB=1`, Thin-LTO релиз.

</details>

---

<a id="frame-generation"></a>
## 🎞 Поддержка Frame Generation

| Видеокарта | Генерация кадров | Особенности и ограничения |
| :--- | :---: | :--- |
| **GeForce RTX 40 / RTX 50** | **DLSS Frame Generation** | `2×` на RTX 40; до `6×` на RTX 50 |
| **GeForce RTX 20 / RTX 30** | **AMD FSR 3 Frame Generation** *(или мод [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker))* | **FSR 3:** до `2×`, живое переключение в `F1`, требует включённый DLSS |
| **Другие карты (без DLSS)** | **Нет** | FSR 3 FG требует включённый DLSS upscaling |

---

<a id="quick-start"></a>
## ⚡ Quick Start: Установка и запуск (v2.1 / Stage 18)

> [!TIP]
> **Ничего собирать не нужно — 1 ZIP-архив и 4 простых шага (~30с загрузка прямо в 3D-мир)!**

### 📦 Шаг 1 — Скачай и распакуй один архив
Скачай **`VIctory-Hydra-v2.1-Stage18.zip`** из **[последнего релиза](https://github.com/ToLIManl/VIctory-Hydra/releases/latest)** и распакуй **все файлы** прямо в папку с игрой (`v1.0.2.1`) рядом с `game_scarlett_master.exe`:

| Файл в архиве | Для чего нужен |
| :--- | :--- |
| **`victory.exe`** | Движок VIctory-Hydra v2.1 (Thin-LTO, Levels 1–3 RAM/VRAM Split + Wave A) |
| **`Setup-VIctory.cmd`** | **Установщик в 1 клик** — сам качает D3D12 Agility SDK + NVIDIA DLSS + AMD FSR 3 |
| **`Warm-Shaders.cmd`** | *(Рекомендуется 1 раз)* Оффлайн-прекомпилятор шейдеров на все потоки ЦП |
| **`Play-VIctory.cmd`** | Главный лаунчер с **умным Авто-Тюнингом** (`Auto-Tune.ps1`), Levels 1–3 и патчами RAGE 9 |
| **`Update-VIctory.cmd`** | **Обновление в 1 клик** — сам качает новый релиз с GitHub и сохраняет твои настройки |
| **`user-overrides.txt`** | Простой текстовый файл, чтобы вручную переопределить любой параметр Авто-Тюнинга |
| **`Get-*.cmd`** | Отдельные загрузчики (`DLSS` / `FSR` / `D3D12`) |
| **`README-INSTALL.txt`** | Короткая памятка прямо внутри архива |

### 🛠 Шаг 2 — Запусти `Setup-VIctory.cmd` (1 раз)
Дважды кликни **`Setup-VIctory.cmd`** — скрипт сам скачает официальные DLL напрямую с серверов Microsoft, NVIDIA и AMD (с проверкой цифровой подписи и SHA-256):
- **Microsoft D3D12 Agility SDK** (`D3D12\D3D12Core.dll`, ~22 МБ) — нужен для Windows 10 (Shader Model 6.6).
- **NVIDIA Streamline / DLSS** (~70 МБ) — DLSS Super Resolution + FG для RTX 40/50.
- **AMD FidelityFX FSR 3** (~30 МБ) — живой `2×` Frame Generation для RTX 20/30/40/50.

### 🔥 Шаг 3 — Прогрей шейдеры (рекомендуется 1 раз)
Дважды кликни **`Warm-Shaders.cmd`** — он оффлайн скомпилирует все `VICTORY_BVH_MISS=1` шейдеры и нужные пайплайны на всех потоках ЦП.
- Уже готовые шейдеры пропускаются автоматически — можно в любой момент нажать `Ctrl+C` и продолжить позже!

### ▶ Шаг 4 — Запускай и настраивай в игре
Дважды кликни **`Play-VIctory.cmd`** (если появится Windows SmartScreen — *«Подробнее» → «Выполнить в любом случае»*).
- После прогрева игра загружается в живой 3D-мир примерно за **~30 секунд** (до 1 минуты на холодную).
- **`F1`** в игре — **живое меню Hydra** (DLSS, FSR 3 FG `1× ↔ 2×`, пресеты графики + `[ UNDO PRESET ]`, чувствительность мыши).
- **`F3`** в игре — оверлей статистики FPS и времени кадра.

> [!NOTE]
> **Советы по железу:**
> - **HDD и SSD:** `Play-VIctory.cmd` сам определяет HDD и сериализует чтение с диска, оставляя 4 параллельных воркера на SSD-кэш и декодирование (`VICTORY_DSTORAGE_WORKERS=4`).
> - **ПК с 16 ГБ ОЗУ:** пропиши `VICTORY_STREAM_POOL_MB=4608` в `Play-VIctory.cmd` — это срежет `−1.6 ГБ` прямо внутри стриминг-пула RAGE 9 при полном качестве графики Series X! (На 32 ГБ ОЗУ оставляй `0` = полный пул `6,236 MiB`.)
> - **RTX 20 / 30:** оставляй `VICTORY_PORT_CONSTANTS=0` и включай **FSR 3 Frame Generation** в `F1`.
> - **RTX 40 / 50:** в меню `F1` переключи `FRAME GEN TYPE` на **DLSS**.

---

## 📜 История разработки и лог обновлений

Хочешь увидеть весь путь разработки от самого начала (Stage 1) до v2.1 (Stage 18)? Открой отдельную страницу **[CHANGELOG.md](CHANGELOG.md)** на GitHub или разверни список этапов ниже:

<details>
<summary><b>🗂 Нажми, чтобы развернуть все этапы разработки (Stage 1 → Stage 18)</b></summary>

- **🚀 v2.1 (Stage 18 — Текущий):** загрузка в 3D-мир за ~30с (прогрев) / ≤ 1 мин (холодная), **архитектура разделения RAM/VRAM Levels 1 + 2A + 2B + 3** (`WDDM Shared` `7.5 ГБ → ~2.3–2.7 ГБ`, разреженные `MEM_DECOMMIT` зеркала + 10с idle-сброс, `DiscardVirtualMemory` для текстур в VRAM, zero-copy overflow, честная статистика XMem, Series X `VICTORY_STREAM_POOL_MB`), `REMAP_LIMIT` ×8 (`0 due / 0f`), 20 ГБ SSD-кэш, Wave A.
- **🛠 v2.0.2 (Stage 17.2):** фикс чёрного экрана на 32 ГБ ПК (`#31`) и автопоиска DLSS/FSR3 SDK (`#30`).
- **⚡ v2.0.1 (Stage 17.1):** Wave 8 (`take_blocks`, `PAIRED_LANES`), PRs `#25–#28`, `NAN_SCRUB`, разблокировка воркеров пайплайнов.
- **🔥 v2.0 (Stage 17):** крупная переработка ядра — живое `F1`-меню Hydra, пресеты + `[ UNDO PRESET ]`, живой FSR 3 FG `1× ↔ 2×`, Волны 1–7 (`SECTION_MB=16`, `TITLE_SUBMIT_MERGE`, `GPU_ONLY`, `DIGEST_AES`, `AMBIENT_CLEAN`).
- **🎛 Stage 16 / 16.1:** современное `F1`-меню с мышью, GTA 5 KBM + нативная мышь + Raw Keyboard Input, быстрая пауза/карта, 8 ГБ SSD BCPack v2 кэш, Волны 1–3A.
- **🔧 Stage 15:** бинарные патчи движка RAGE 9 `1.0.2.1` (тени, волюметрика, деревья, трава, тесселяция, LOD, ring-init guard), живой профилировщик GPU-шейдеров и барьеров.
- **📐 Stages 12–14:** управление LOD/cull в RAGE 9, `split_lds`, Enhanced Barriers, VRS Tier 2, `VICTORY_BVH_MISS=1`, установщик `Setup-VIctory.cmd`.
- **🧱 Stages 8–10:** NVIDIA DLSS SR, AMD FSR 3 FG, `WC_NO_BACK`, batched GPU detile, WavePairs, DXIL-оптимизации.
- **🌱 Stages 1–7B:** первый объединённый форк VIctory-Hydra (`cool_fox` + `foxhound` + `VIctory-NVIDIA` + комьюнити).

➡️ **[Открыть полный подробный CHANGELOG.md](CHANGELOG.md)**

</details>

---

<a id="credits"></a>
## 🙏 Благодарности (Credits & Acknowledgments)
Проект основан на потрясающей работе открытого сообщества VIctory — огромное спасибо авторам и контрибьюторам **Portheon Leonida Edition**, **cool_fox**, **VIctory-NVIDIA / VIctory-NVIDIA-RT**, **Solstice v3**, **mandy** и **SlaktarnVI**, чьи исследования и инженерные решения сделали возможным релиз v2.1.
