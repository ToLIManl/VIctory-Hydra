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

---

# 🚀 КРУПНОЕ ОБНОВЛЕНИЕ — VIctory-Hydra v2.0 (Stage 17)

> [!IMPORTANT]
> **КРУПНАЯ ПЕРЕРАБОТКА ДВИЖКА:** VIctory-Hydra v2.0 объединяет полностью обновлённое ядро рантайма, **живое F1-меню Hydra**, **бинарные патчи RAGE 9 (Stage 15–17)** и **7 замеренных волн оптимизаций** — сохраняя оригинальное консольное качество картинки и резко снижая нагрузку на ЦП и статтеры!

### 🔥 Что нового в v2.0 (Stage 17)
- **Новое ядро + Живое F1-меню Hydra:**
  - Полноценное **меню настроек по `F1`** прямо в игре: DLSS Super Resolution, живое переключение **FSR 3 Frame Generation (1× ↔ 2×)**, Reflex, VRS, Ambient/Specular/Chroma Scrub, чувствительность мыши (`0.2..3.0`, исправлен баг с 33× завышением), Invert Y.
  - Отдельная вкладка **GRAPHICS PRESETS** (`LOW / MEDIUM / HIGH / ULTRA`) с кнопкой отката **`[ UNDO PRESET ]`** в один клик.
  - Нативный захват мыши Windows с мгновенным освобождением курсора по `F1` (`VICTORY_NATIVE_MOUSE=1`).
- **7 волн измеренных оптимизаций ЦП, памяти и анти-статтера (`BENCHMARK_LOG.md`):**
  - **Статтеры ≥100 мс снижены в 3.5×:** `11.9% → 2.6%` (`0` фризов ≥1000 мс, худший спайк упал с `1135 мс → 392 мс`), **p10 lows +36%** (`9.9 → 13.5 FPS` реальных / **~32 FPS** с FSR 3 FG на RTX 3060 12 GB + Ryzen 5 5600X).
  - **Горячий путь ЦП и дескрипторов:** 2-уровневый битмап `Slots`, 4-way TLS-кэш `PLACED_SHAPE_CACHE` (8 192 слота), 3-поточный пул `victory-aside-0..2` + `VICTORY_COMING_AT_SUBMIT=1`, параллельный `texback::land_many` + `TICKETS` `RwLock`, асинхронный `victory-release` для COM-освобождения, быстрый путь `LOOSE.read()` + 4 096-слотовый TLS-кэш `FOUND`, O(1) `PageSet` в `xmem` + `GROUP=512`, `HEAP_ROUND=64`, thread-local `Layout::walk` `RUNS`.
  - **Lock-free и ввод:** lock-free проверка `kept_raw` (−0.2 ядра ЦП), переиспользование TLS `KEPT_TOUCHES`/`KEPT_LISTS`, Raw Keyboard Input (убирает 30 000 вызовов `GetAsyncKeyState/с`, −0.4 ядра ЦП), `VICTORY_MAP_RUNS=1`.
  - **Экспериментальные `[EXP]`-фичи (все включаются/выключаются `0`/`1` в `Play-VIctory.cmd` и пишут маркеры `[EXP]` в лог):**
    - `VICTORY_EXP_SECTION_MB=16` — разбивает физические аллокации по 16 МиБ, убирая кернел-фризы Windows при быстрой езде.
    - `VICTORY_EXP_TITLE_SUBMIT_MERGE=1` — хирургический патч RAGE 9 `1.0.2.1` (`+0x248211b`), склеивающий разорванные пакеты `ExecuteCommandListsX` в один сабмит.
    - `VICTORY_EXP_GPU_ONLY=1` — исключает 2.2 ГБ GPU-only RT aliasing-пула из `watch` и `Shadow::refresh`.
    - `VICTORY_EXP_DIGEST_AES=1` — 8-линейное аппаратное **AES-NI** хеширование текстур (`70–143 ГБ/с` вместо `23.5 ГБ/с`).
    - `VICTORY_EXP_AMBIENT_CLEAN=1` — не даёт мелким вторичным/PIP-вьюпортам затирать основные GI-буферы.
  - **GPU, стриминг и сборка:** `VICTORY_BVH_MISS=1` (−8–15 мс GPU), `VICTORY_STORE_BESIDE=1` (−60–77% накладных расходов guard-фолтов), фикс утечки VRAM `wholly_unmapped` (>4 МБ), безопасный для HDD режим `DSTORAGE_WORKERS=1` + `DECODE_WORKERS=4` + 8 ГБ SSD-кэш BCPack, Thin-LTO (`lto = "thin"`) релизный бинарник и автономный оффлайн-прекомпилятор `Warm-Shaders.cmd`.

---

## ⚡ Быстрая установка и запуск (один архив — 4 шага)

Ничего компилировать не нужно:

1. **Скачай один ZIP-архив** (`VIctory-Hydra-v2.0-Stage17.zip`) со страницы
   [последнего релиза VIctory-Hydra](https://github.com/ToLIManl/VIctory-Hydra/releases/latest). Внутри уже собрано всё нужное:
   - `victory.exe` — движок VIctory-Hydra v2.0 (Thin-LTO)
   - `Setup-VIctory.cmd` — 1-клик загрузчик официальных DLL (D3D12 Agility SDK + NVIDIA DLSS + AMD FSR 3)
   - `Play-VIctory.cmd` — настроенный лаунчер (Волны 1–7, патчи RAGE 9 и `[EXP]`-флаги)
   - `Warm-Shaders.cmd` — *(рекомендуется один раз)* оффлайн-прекомпилятор шейдеров на все потоки ЦП
   - `Get-NVIDIA-DLSS.cmd`, `Get-AMD-FSR.cmd`, `Get-D3D12.cmd` — отдельные загрузчики
   - `README-INSTALL.txt` — короткая памятка по установке
2. **Распакуй все файлы из архива** в папку со **своим дампом** Xbox Series билда v1.0.2.1 — прямо рядом с `game_scarlett_master.exe` (или в подпапку: `Play-VIctory.cmd` сам найдёт `game_scarlett_master.exe` в текущей папке, `..\Game` или `..\..\Game`).
3. **Один раз запусти `Setup-VIctory.cmd`** — скрипт сам скачает официальные сторонние DLL с серверов Microsoft, NVIDIA и AMD (каждый файл проверяется по цифровой подписи и SHA-256):
   - **Microsoft D3D12 Agility SDK** (`D3D12\D3D12Core.dll`, ~22 МБ) — обязателен для Windows 10 (Shader Model 6.6).
   - **NVIDIA Streamline / DLSS** (~70 МБ) — DLSS Super Resolution + DLSS Frame Generation на RTX 40/50.
   - **AMD FidelityFX FSR 3** (~30 МБ) — живой 2× Frame Generation на RTX 20/30/40/50.
4. **Прекомпиляция и запуск:**
   - *(Рекомендуется один раз после обновления версии или драйвера GPU)* Запусти **`Warm-Shaders.cmd`**, чтобы оффлайн скомпилировать все DXIL-шейдеры и используемые пайплайны (можно нажать `Ctrl+C` в любой момент и продолжить позже).
   - Запусти **`Play-VIctory.cmd`** (если Windows SmartScreen выдаст предупреждение, нажми «Подробнее» → «Выполнить в любом случае»).
   - В игре нажми **`F1`** для живого меню настроек (DLSS, FSR 3 FG 1×/2×, пресеты графики + `[ UNDO PRESET ]`, чувствительность мыши). **`F3`** — оверлей статистики.

> [!TIP]
> **Полезные советы по настройке:**
> - **Владельцам SSD:** если `.rpf`-файлы игры лежат на NVMe/SATA SSD, можно выставить `VICTORY_DSTORAGE_WORKERS=2` в `Play-VIctory.cmd` (на механическом HDD обязательно оставляй `1`, чтобы не было 5–10-секундных пауз при езде).
> - **RTX 40 / 50:** в меню `F1` можно переключить `FRAME GEN TYPE` на `DLSS`. **RTX 20 / 30:** оставляй `VICTORY_PORT_CONSTANTS=0` (узкое место PCIe на Ampere) и используй `FSR 3` Frame Generation в `F1`.
> - Все `[EXP]`-флаги внизу `Play-VIctory.cmd` можно переключать `0`/`1` независимо друг от друга.

---

## 🎞 Поддержка Frame Generation

| Видеокарта | Генерация кадров | Ограничения |
| --- | --- | --- |
| GeForce RTX 40 и RTX 50 | **DLSS Frame Generation** | 2× на RTX 40; выше 2× (до 6×) требуется RTX 50 |
| GeForce RTX 20 и RTX 30 | **AMD FSR 3 Frame Generation** (или сторонний мод [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker)) | FSR 3: до **2×**, требует включённый DLSS upscaling |
| Другие карты (без DLSS) | **Нет** | FSR 3 FG требует включённый DLSS upscaling |

---

## 🙏 Благодарности (Credits & Acknowledgments)
Проект основан на потрясающей работе открытого сообщества VIctory — огромное спасибо авторам и контрибьюторам **Portheon Leonida Edition**, **cool_fox**, **VIctory-NVIDIA / VIctory-NVIDIA-RT**, **Solstice v3**, **mandy** и **SlaktarnVI**, чьи исследования и инженерные решения сделали возможным релиз v2.0.
