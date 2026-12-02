<p align="center">
  <img src="docs/banner.jpg" alt="VIctory-Hydra — Unified D3D12 Runtime, Shader Recompiler &amp; Engine Toolkit" width="100%">
</p>

<h1 align="center">VIctory-Hydra v2.0 (Stage 17)</h1>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Graphics-Direct3D%2012%20(Agility%201.620.2%20%2B%20SM%206.6)-76B900?style=flat-square" alt="D3D12">
  <img src="https://img.shields.io/badge/Release-v2.0%20(Stage%2017)-ff2e7e?style=flat-square" alt="Stage 17">
  <img src="https://img.shields.io/badge/Language-Rust%20(MSVC%20Thin--LTO)-orange?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square" alt="License">
</p>

<p align="center">
  <b>Язык:</b> <a href="README.md">English</a> · <b>Русский</b>
</p>

<p align="center">
  <img src="docs/progress-ru.svg" alt="Трекер прогресса VIctory-Hydra v2.0 Stage 17" width="100%">
</p>

<p align="center">
  <a href="#quick-start"><img src="https://img.shields.io/badge/%E2%9A%A1_Quick_Start-%D0%9A_%D1%83%D1%81%D1%82%D0%B0%D0%BD%D0%BE%D0%B2%D0%BA%D0%B5-ff2e7e?style=for-the-badge" alt="Quick Start"></a>
  &nbsp;
  <a href="https://github.com/ToLIManl/VIctory-Hydra/releases/latest"><img src="https://img.shields.io/badge/%E2%AC%87%EF%B8%8F_%D0%A1%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C-v2.0_Stage_17_ZIP-00d2ff?style=for-the-badge" alt="Скачать v2.0 ZIP"></a>
  &nbsp;
  <a href="#frame-generation"><img src="https://img.shields.io/badge/%F0%9F%8E%9E_Frame_Gen-DLSS_%2B_FSR_3-ff9f43?style=for-the-badge" alt="Frame Generation"></a>
  &nbsp;
  <a href="#credits"><img src="https://img.shields.io/badge/%F0%9F%99%8F_Credits-%D0%91%D0%BB%D0%B0%D0%B3%D0%BE%D0%B4%D0%B0%D1%80%D0%BD%D0%BE%D1%81%D1%82%D0%B8-6c5ce7?style=for-the-badge" alt="Credits"></a>
</p>

---

# 🚀 КРУПНОЕ ОБНОВЛЕНИЕ — VIctory-Hydra v2.0 (Stage 17)

> [!IMPORTANT]
> **КРУПНАЯ ПЕРЕРАБОТКА ДВИЖКА:** VIctory-Hydra v2.0 объединяет полностью обновлённое ядро рантайма, **живое `F1`-меню Hydra**, **бинарные патчи RAGE 9 (Stage 15–17)** и **7 замеренных волн оптимизаций** — сохраняя оригинальное консольное качество картинки и резко снижая нагрузку на ЦП и статтеры!

### 📊 Измеренный прирост производительности (`BENCHMARK_LOG.md`)
*Эталонный стенд: **RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + HDD** (`1080p`, DLSS Performance)*

| Метрика | Было (Волна 3) | Стало (Волны 6–7) | Результат |
| :--- | :---: | :---: | :---: |
| **p10 Low FPS (реальные)** | `9.9 FPS` | **`13.5 FPS`** | **+36% к просадкам** |
| **Медианный FPS (реал / FSR 3 FG 2×)** | `13.6 FPS` | **`15.9 FPS` / `~32 FPS`** | **+17% реал · 2× с FG** |
| **Статтеры ≥ 100 мс** | `11.9%` | **`2.6%`** | **В 3.5× меньше рывков** |
| **Фризы ≥ 1 000 мс** | пик `1135 мс` | **`0` кадров** (макс `392 мс`) | **Ноль секундных фризов** |
| **ЦП `prep` / `refreshes` / `guard`** | `48.5 / 28.0 / 6.2 мс` | **`38.4 / 18.9 / 1.4 мс`** | **−21% / −33% / −77%** |

---

### 🔥 Главные фишки v2.0

- **🎛 Живое `F1`-меню Hydra** — переключение без перезапуска: **DLSS Super Resolution**, **AMD FSR 3 Frame Generation (1× ↔ 2×)**, **Reflex**, **VRS**, **Ambient / Specular / Chroma Scrub**, **чувствительность мыши (`0.2..3.0`)** и **Invert Y**.
- **🎨 Пресеты графики + `[ UNDO PRESET ]`** — отдельная вкладка (`LOW / MEDIUM / HIGH / ULTRA`) с мгновенным откатом в один клик, чтобы не потерять свои тонкие настройки.
- **🖱 Нативная мышь и Raw Keyboard Input** — мгновенное освобождение/захват курсора по `F1` (`VICTORY_NATIVE_MOUSE=1`), исправлен баг с 33× сенсой мыши, а Raw Keyboard Input убирает 30 000 вызовов `GetAsyncKeyState/с` (−0.4 ядра ЦП).
- **💾 Стриминг без фризов на HDD + 8 ГБ SSD-кэш** — `DSTORAGE_WORKERS=1` + `DECODE_WORKERS=4` убирает 5–10-секундные зависания при езде с HDD, плюс 8 ГБ SSD-кэш BCPack и многопоточный оффлайн-прекомпилятор `Warm-Shaders.cmd`.

---

### 🧪 Экспериментальные `[EXP]`-флаги движка
*Все флаги сгруппированы внизу `Play-VIctory.cmd`, пишут маркеры `[EXP]` в `victory-console.log` и переключаются `0` / `1` независимо:*

| Флаг | По умолчанию | Что делает |
| :--- | :---: | :--- |
| `VICTORY_EXP_SECTION_MB` | `16` | Разбивает 6.1 ГиБ аллокации на секции по 16 МиБ — убирает кернел-фризы Windows при езде |
| `VICTORY_EXP_TITLE_SUBMIT_MERGE` | `1` | Хирургический патч RAGE 9 `1.0.2.1` (`+0x248211b`), склеивающий разорванные пакеты `ExecuteCommandListsX` в один вызов |
| `VICTORY_EXP_GPU_ONLY` | `1` | Исключает 2.2 ГБ GPU-only RT aliasing-пула из `watch` и `Shadow::refresh` |
| `VICTORY_EXP_DIGEST_AES` | `1` | 8-линейное аппаратное **AES-NI** хеширование текстур (`70–143 ГБ/с` вместо `23.5 ГБ/с`) |
| `VICTORY_EXP_AMBIENT_CLEAN` | `1` | Не даёт мелким вторичным / PIP-вьюпортам затирать основные GI-буферы |

<details>
<summary><b>🔧 Подробный технический список изменений (Волны 1–7)</b></summary>

- **Горячий путь ЦП и дескрипторов:** 2-уровневый битмап `Slots`, 4-way TLS-кэш `PLACED_SHAPE_CACHE` (8 192 слота), 3-поточный пул `victory-aside-0..2` + `VICTORY_COMING_AT_SUBMIT=1`, параллельный `texback::land_many` + `TICKETS` `RwLock`, асинхронный `victory-release` для COM-освобождения, быстрый путь `LOOSE.read()` + 4 096-слотовый TLS-кэш `FOUND`, O(1) `PageSet` в `xmem` + `GROUP=512`, `HEAP_ROUND=64`, thread-local `Layout::walk` `RUNS`.
- **Lock-free и синхронизация:** lock-free проверка `kept_raw` (−0.2 ядра ЦП), переиспользование TLS `KEPT_TOUCHES` / `KEPT_LISTS`, `VICTORY_MAP_RUNS=1`.
- **GPU и память:** `VICTORY_BVH_MISS=1` (−8–15 мс GPU), `VICTORY_STORE_BESIDE=1` (−60–77% накладных расходов guard-фолтов), фикс утечки VRAM `wholly_unmapped` (>4 МБ), восстановлены полные LOD машин (`LOD_SCALE=0.75`), релизная сборка с Thin-LTO (`lto = "thin"`).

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
## ⚡ Quick Start: Установка и запуск (v2.0 / Stage 17)

> [!TIP]
> **Ничего собирать не нужно — 1 ZIP-архив и 4 простых шага!**

### 📦 Шаг 1 — Скачай и распакуй один архив
Скачай **`VIctory-Hydra-v2.0-Stage17.zip`** из **[последнего релиза](https://github.com/ToLIManl/VIctory-Hydra/releases/latest)** и распакуй **все файлы** прямо в папку с игрой (`v1.0.2.1`) рядом с `game_scarlett_master.exe`:

| Файл в архиве | Для чего нужен |
| :--- | :--- |
| **`victory.exe`** | Движок VIctory-Hydra v2.0 (Thin-LTO) |
| **`Setup-VIctory.cmd`** | **Установщик в 1 клик** — сам качает D3D12 Agility SDK + NVIDIA DLSS + AMD FSR 3 |
| **`Warm-Shaders.cmd`** | *(Рекомендуется 1 раз)* Оффлайн-прекомпилятор шейдеров на все потоки ЦП |
| **`Play-VIctory.cmd`** | Главный настроенный лаунчер (Волны 1–7 + патчи RAGE 9 + `[EXP]`-флаги) |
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
- **`F1`** в игре — **живое меню Hydra** (DLSS, FSR 3 FG `1× ↔ 2×`, пресеты графики + `[ UNDO PRESET ]`, чувствительность мыши).
- **`F3`** в игре — оверлей статистики FPS и времени кадра.

> [!NOTE]
> **Советы по железу:**
> - **Если игра на SSD:** можно поставить `VICTORY_DSTORAGE_WORKERS=2` в `Play-VIctory.cmd` (на механическом HDD обязательно оставляй `1`).
> - **RTX 20 / 30:** оставляй `VICTORY_PORT_CONSTANTS=0` (узкое место PCIe на Ampere) и включай **FSR 3 Frame Generation** в `F1`.
> - **RTX 40 / 50:** в меню `F1` переключи `FRAME GEN TYPE` на **DLSS**.

---

<a id="credits"></a>
## 🙏 Благодарности (Credits & Acknowledgments)
Проект основан на потрясающей работе открытого сообщества VIctory — огромное спасибо авторам и контрибьюторам **Portheon Leonida Edition**, **cool_fox**, **VIctory-NVIDIA / VIctory-NVIDIA-RT**, **Solstice v3**, **mandy** и **SlaktarnVI**, чьи исследования и инженерные решения сделали возможным релиз v2.0.
