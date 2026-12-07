<p align="center">
  <img src="docs/banner.jpg" alt="VIctory-Hydra — Единый D3D12-рантайм, рекомпилятор шейдеров и движковый тулкит" width="100%">
</p>

<p align="center">
  <a href="https://portwatch-vi.xyz/lab/#report/victory-hydra" target="_blank">
    <img src="docs/portwatch-report-ru.svg" alt="PortWatch VI Lab — Отправить репорт теста Victory Hydra 3.0" width="100%">
  </a>
</p>

<h1 align="center">🔥 Victory Hydra 3.0 (Stage 21) — ОГРОМНОЕ ОБНОВЛЕНИЕ ДВИЖКА 🔥</h1>

<p align="center">
  <img src="https://img.shields.io/badge/%D0%9E%D0%93%D0%A0%D0%9E%D0%9C%D0%9D%D0%9E%D0%95_%D0%9E%D0%91%D0%9D%D0%9E%D0%92%D0%9B%D0%95%D0%9D%D0%98%D0%95-3.0_(Stage_21)-d90429?style=for-the-badge" alt="ОГРОМНОЕ ОБНОВЛЕНИЕ 3.0">
  <img src="https://img.shields.io/badge/%2B150_000_%D1%81%D1%82%D1%80%D0%BE%D0%BA_%D0%BA%D0%BE%D0%B4%D0%B0_%D0%B4%D0%BE%D0%B1%D0%B0%D0%B2%D0%B8%D0%BB%D0%BE%D1%81%D1%8C!-2ea043?style=for-the-badge" alt="150 000 строк кода добавилось">
  <img src="https://img.shields.io/badge/%D0%9D%D0%B0%D1%82%D0%B8%D0%B2_FPS-25%2B_FPS_(%D0%91%D0%95%D0%97_Frame_Gen!)-ff7b00?style=for-the-badge" alt="25+ FPS Натив">
  <img src="https://img.shields.io/badge/%D0%A2%D1%91%D0%BF%D0%BB%D1%8B%D0%B9_%D1%81%D1%82%D0%B0%D1%80%D1%82-~10_%D1%81%D0%B5%D0%BA%D1%83%D0%BD%D0%B4-ffd000?style=for-the-badge" alt="Старт 10 секунд">
  <img src="https://img.shields.io/badge/%D0%A0%D0%B5%D0%B9%D1%82%D1%80%D0%B5%D0%B9%D1%81%D0%B8%D0%BD%D0%B3-DXR_1.1_(%D0%AD%D0%BA%D1%81%D0%BF%D0%B5%D1%80.)-ff2442?style=for-the-badge" alt="Экспериментальный DXR 1.1 RT">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Graphics-Direct3D%2012%20(Enhanced%20Barriers%20%2B%20SM%206.6)-76B900?style=flat-square" alt="D3D12">
  <img src="https://img.shields.io/badge/%D0%9F%D1%80%D0%BE%D0%B3%D1%80%D0%B5%D0%B2_%D1%88%D0%B5%D0%B9%D0%B4%D0%B5%D1%80%D0%BE%D0%B2-%D0%BD%D0%B0_48%25_%D0%B1%D1%8B%D1%81%D1%82%D1%80%D0%B5%D0%B5_(1.92x)-00c853?style=flat-square" alt="Ускорение шейдеров 48%">
  <img src="https://img.shields.io/badge/Language-Rust%20(Thin--LTO%20%2B%20rust--lld)-orange?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square" alt="License">
</p>

<p align="center">
  <b>Язык:</b> <a href="README.md">English (README.md)</a> · <b>Русский</b> · <a href="CHANGELOG.md">📜 Полный лог разработки</a>
</p>

<p align="center">
  <img src="docs/progress-ru.svg" alt="Трекер прогресса Victory Hydra 3.0 Stage 21 — 90.0%, стабильные 25+ FPS натив" width="100%">
</p>

<p align="center">
  <a href="#prerequisites"><img src="https://img.shields.io/badge/%E2%9A%A0%EF%B8%8F_%D0%A2%D1%80%D0%B5%D0%B1%D0%BE%D0%B2%D0%B0%D0%BD%D0%B8%D1%8F-%D0%A1%D0%BD%D0%B0%D1%87%D0%B0%D0%BB%D0%B0_%D0%BF%D1%80%D0%BE%D1%87%D0%B8%D1%82%D0%B0%D0%B9-d90429?style=for-the-badge" alt="Требования"></a>
  &nbsp;
  <a href="#quick-start"><img src="https://img.shields.io/badge/%E2%9A%A1_Quick_Start-%D0%A3%D1%81%D1%82%D0%B0%D0%BD%D0%BE%D0%B2%D0%BA%D0%B0_v3.0-ff7b00?style=for-the-badge" alt="Установка"></a>
  &nbsp;
  <a href="https://github.com/ToLIManl/VIctory-Hydra/releases/latest"><img src="https://img.shields.io/badge/%E2%AC%87%EF%B8%8F_%D0%A1%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C-v3.0_Stage_21_ZIP-ffd000?style=for-the-badge" alt="Скачать v3.0 ZIP"></a>
  &nbsp;
  <a href="#build-from-source"><img src="https://img.shields.io/badge/%F0%9F%9B%A0_%D0%A1%D0%B1%D0%BE%D1%80%D0%BA%D0%B0-%D0%98%D0%B7_%D0%B8%D1%81%D1%85%D0%BE%D0%B4%D0%BD%D0%B8%D0%BA%D0%BE%D0%B2-00d2ff?style=for-the-badge" alt="Сборка из исходников"></a>
  &nbsp;
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/%F0%9F%93%9C_%D0%98%D1%81%D1%82%D0%BE%D1%80%D0%B8%D1%8F-%D0%92%D1%81%D0%B5_%D1%8D%D1%82%D0%B0%D0%BF%D1%8B-00b894?style=for-the-badge" alt="Полный CHANGELOG"></a>
</p>

---

> [!TIP]
> ```diff
> + +150 000 строк кода добавилось в Victory Hydra 3.0!
> ```

> [!CAUTION]
> ### 🚨 ВНИМАНИЕ: ОГРОМНОЕ ОБНОВЛЕНИЕ — Victory Hydra 3.0 (Stage 21)!
> **Все предыдущие версии (`v2.1 Stage 18` и старее) УСТАРЕЛИ и БОЛЬШЕ НЕ РЕКОМЕНДУЮТСЯ.**
>
> `v3.0` — это колоссальный скачок на совершенно новое ядро рендера и памяти:
> - **Стабильные `25+ FPS` НАТИВНО (БЕЗ генерации кадров!)** на **RTX 3060 12 GB + Ryzen 5 5600X + HDD** (до **28–35 FPS** на трассах и мостах, и **~50+ FPS** с FSR 3 / DLSS Frame Generation `2×`!).
> - **~10 секунд тёплый старт** прямо в 3D-мир (вместо ~30с в v2.1 и 2–4+ мин в v2.0).
> - **Прогрев шейдеров ускорен почти в 2 раза (`−48%`, `1.92×` быстрее)** благодаря `#1769` + `#687`.
> - **Поддержка аппаратного рейтрейсинга (`DXR 1.1` `RayQuery`) — экспериментально**, включается одной кнопкой в меню **`F1`** (по умолчанию выключен).
> - **Новый интерактивный мастер настройки (`Setup-VIctory.cmd`)** — выбирай между **Оригинальным проверенным профилем создателя** или **Экспериментальной автонастройкой под твой ПК** (подстраивает и настройки `F1`, и движковые флаги `.cmd`, всё обратимо в 1 клик!).

> [!WARNING]
> ### ⚡ ДВЕ ОБЯЗАТЕЛЬНЫЕ РЕКОМЕНДАЦИИ ПЕРЕД ЗАПУСКОМ v3.0
> 1. **ОБЯЗАТЕЛЬНО запусти `Warm-Shaders.cmd` один раз перед игрой!** В v3.0 транслятор шейдеров **ускорен почти в 2 раза (`−48%`)**, поэтому прогрев проходит заметно быстрее, чем раньше — **если пропустить `Warm-Shaders.cmd`, игра будет жёстко лагать и фризить** во время компиляции шейдеров на лету! После одного прогрева каждый запуск занимает **~10 секунд**.
> 2. **Рекомендуется использовать сохранение уже после пролога!** Запуск с открытого мира после пролога даёт самую стабильную и плавную картинку без тяжёлых переходов вступительных сцен (импорт через **`F1` → `IMPORT SAVE`** или папку `%LOCALAPPDATA%\VIctory\data\7952987A\saves`).

---

## 🔥 Что изменилось в v3.0 (Коротко)

*Подробный технический список изменений — в **[CHANGELOG.md](CHANGELOG.md)** и в **[описании релиза на GitHub](https://github.com/ToLIManl/VIctory-Hydra/releases/latest)**.*

- **🚀 Полное ядро `larp v1.2` (подсистемы S0–S16):** отложенное освобождение слотов, 128 МБ placed-кучи, вторые очереди DIRECT+COPY, **D3D12 Enhanced Barriers (`ID3D12Device10`)**, C++17 аллокатор **AMD D3D12 Memory Allocator (`texheap`)**, `bufobj`/`wcdemand`, `heapfeed` (исправление зависания на лодке), **8 параллельных потоков записи команд `subrender`** (`THIN=0`, задержка ~1.1 мс), 21 замена тяжёлых не-RT HLSL-шейдеров и **S12-кэш бинарных PSO-блобов** (~10 с тёплый старт).
- **⚡ Ускорение компиляции шейдеров на `−48%` (`1.92×`):** перенесён быстрый побитово-точный транслятор `#1769` и дедупликация промахов `#687` (`180.2 с → 93.9 с` на 1 000 реальных шейдеров).
- **🌟 Экспериментальный аппаратный рейтрейсинг (`DXR 1.1`):** переключается в **`F1` → `EXPERIMENTAL` → `HARDWARE RAY TRACING`** (выкл. по умолчанию). При `RT=ON` работает ленивый прогрев RT PSO (`62 349 → 5 251`), CPU-бюджет BVH `2.0 мс/кадр` и 16 МБ BLAS slab-пул; при `RT=OFF` BVH и проблемный ray-miss на непрозрачных отключены — **без фиолетовых блёсток** и с **чистой водой**.
- **🎨 Исправления графики, теней и воды:** перенесены Wave32-фиксы `#1691` + **PR `#2586`** (10 оставшихся тайловых шейдеров теней `CS_ShadowRenderTiled*` в `LanePairs` за флагом `VICTORY_LS_TILED_SHADOW_PAIRS=1`), чистая вода `TV_GenerateTiles`, дефолт `VICTORY_QUAD_BASE_FALLBACK=0` (убирает шлейф теней ночью).
- **🧊 Меньше фризов, рывков и мыла:** исправлена потеря стриминг-пула `6224 MiB` (раньше на 1080p игра тихо сбрасывалась на `3977 MiB`, вызывая мыло и обрывы разметки на мостах); в DirectStorage синхро-команды `Signal`/`Event`/`Status` теперь **не блокируются** на полной очереди (`#1549` + суженный `COLL_PRIO` для коллизии); при включении генерации кадров в `F1` автоматически включается `VICTORY_ASYNC_SUBMIT=1`.
- **📊 Живая `F3`-панель S16 и живые подсказки кнопок:** переключение `F3` (**Компакт / Полная / Выкл**) с реальным индикатором упора `LIMIT: GPU / CPU / SHADERS`; автоматическое переключение подсказок **Геймпад ↔ Клавиатура/Мышь** на лету (раскладка GTA 5 + кастомные бинды).
- **🧭 Новый мастер настройки v3.0 (RU / EN):** сам подхватывает язык Windows (и переключается кнопкой RU/EN в окне), проверяет железо и даёт выбор: **Проверенный профиль создателя** или **Экспериментальная автонастройка под твой ПК** (настраивает и `F1`, и движковые флаги `.cmd`), с возвратом к профилю создателя в 1 клик в любой момент!

---

## 📊 Прирост FPS, задержек и стабильности (Было → Стало)

*Замеры на стенде автора: **RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + HDD 2 ТБ** (1080p, DLSS Performance, **RT ВЫКЛ**).*

| Метрика | Старая v2.0 (Stage 17) | Старая v2.1 (Stage 18 — Устарела) | **НОВАЯ v3.0 (Stage 21)** | Прогресс |
| :--- | :---: | :---: | :---: | :---: |
| **Нативный FPS в игре (БЕЗ Frame Gen!)** | `13.6 FPS` мед. | `15.8–22.2 FPS` | **Стабильные `25+ FPS`** *(28–35 трасса)* | **+60–85% к v2.0** |
| **FPS с генерацией кадров (`2×`)** | `~27–32 FPS` | `~32–44 FPS` | **`~50+ FPS`** *(авто `ASYNC_SUBMIT`)* | **Плавные 50+ FPS** |
| **Тёплый старт до 3D-мира** | `~2–4+ мин` | `~30 с` | **`~10 с`** *(S12 бинарные PSO-блобы)* | **В 3× быстрее v2.1** |
| **Скорость компиляции шейдеров (1000 шт.)** | `~180 с` | `~180 с` | **`93.9 с`** *(`#1769` + `#687`)* | **−48% (`1.92×` быстрее)** |
| **Задержка записи кадра (`THIN=0`, 8 потоков)** | `~15–38 мс` prep | `~10–25 мс` prep | **`~1.1–3.0 мс` prep** | **Меньше задержек ЦП** |
| **Стриминг-пул RAGE 9 (1080p)** | `3977 MiB` *(баг)* | `3977 MiB` *(баг)* | **`6224 MiB` реально активен** | **Чётче дороги и LOD** |
| **Аппаратный рейтрейсинг (`DXR 1.1`)** | Нет | Сломан / фризы | **Экспериментальный в `F1`** *(2 мс BVH)* | **Чистое вкл/выкл** |
| **Архитектура D3D12** | Старые барьеры | Старые барьеры | **Enhanced Barriers + D3D12MA** | **Новый уровень стабильности** |

---

<a id="prerequisites"></a>
## ⚠️ Обязательные требования (БЕЗ этого игра не запустится!)

| Требование | Минимум (обязательно) | Рекомендуется (стенд автора) | Ссылки / Пояснения |
| :--- | :--- | :--- | :--- |
| **Дамп игры** | **Собственный дамп Xbox Series X\|S игры GTA 6 (`v1.0.2.1`)** с файлом `game_scarlett_master.exe` | Тот же (`v1.0.2.1`) | ⚠️ **Репозиторий и релизы НЕ содержат файлов игры.** |
| **ОС** | **Windows 10 x64** *(1909+, нужен Agility SDK через Setup)* или **Windows 11 x64** | **Windows 11 24H2 x64** *(поддержка `GPU_UPLOAD`)* | Актуальные обновления Windows. |
| **Видеокарта** | **D3D12 Shader Model 6.6 + Mesh Shaders Tier 1 (`D3D12_OPTIONS7`)**: NVIDIA **RTX 2060+** или AMD **RX 6600+** *(AMD — экспер.)* | **NVIDIA GeForce RTX 3060 12 GB+** *(RTX 40/50 для DLSS FG; RTX 30/40/50 12 ГБ+ для эксп. RT)* | ❌ **GTX 10xx / RX 5000 / Vega не имеют Mesh Shaders — игра не запустится!** |
| **Драйвер GPU** | Свежий драйвер WHQL Game Ready / Adrenalin | Последняя версия | [Драйверы NVIDIA](https://www.nvidia.com/drivers) · [Драйверы AMD](https://www.amd.com/en/support) |
| **C++ Runtime** | **Microsoft Visual C++ 2015–2022 Redistributable (x64)** | Установлен | [Скачать `vc_redist.x64.exe`](https://aka.ms/vs/17/release/vc_redist.x64.exe) |
| **Процессор** | 64-бит с **AVX2** (минимум 4 ядра / 8 потоков) | **6 ядер / 12 потоков+** (Ryzen 5 5600X и выше) | Больше потоков = быстрее разовый прогрев шейдеров. |
| **ОЗУ и подкачка** | **16 ГБ ОЗУ** + **обязательный файл подкачки `16–24 ГБ` на SSD** *(игре нужно ~25 ГБ commit)* | **32 ГБ+ ОЗУ** + системный файл подкачки на SSD | [Гайд по памяти (`docs/windows-memory.md`)](docs/windows-memory.md): `Win+R` → `sysdm.cpl` → *Дополнительно* → *Виртуальная память*. |
| **Место на SSD** | **~25 ГБ свободно на SSD (`C:` / диск кэша)** под кэш шейдеров и 20 ГБ BCPack-кэш | SSD/NVMe под кэш и игру *(игра на HDD отлично работает через 20 ГБ SSD-кэш!)* | `Setup-VIctory.cmd` докачивает ~122 МБ официальных DLL. |
| **Системные DLL** | **D3D12 Agility SDK + NVIDIA DLSS + AMD FSR 3** | Ставятся автоматически в 1 клик через **`Setup-VIctory.cmd`** | Скачиваются напрямую с серверов Microsoft, NVIDIA и AMD (SHA-256). |

---

<a id="quick-start"></a>
## ⚡ Quick Start: Новая установка и запуск v3.0 (ничего компилировать не нужно!)

> [!TIP]
> **5 простых шагов от архива до стабильных 25+ FPS нативно (~10 секунд старт после прогрева)!**

### 📦 Шаг 1 — Скачай и распакуй `Victory-Hydra-3.0-Stage21.zip`
1. Скачай **`Victory-Hydra-3.0-Stage21.zip`** из **[последнего релиза на GitHub](https://github.com/ToLIManl/VIctory-Hydra/releases/latest)**.
2. Распакуй **ВСЕ файлы и папки** прямо в папку с игрой (`v1.0.2.1`) рядом с **`game_scarlett_master.exe`** (при обновлении с v2.x — с заменой старых файлов).

### 🛠 Шаг 2 — Запусти `Setup-VIctory.cmd` (Установка DLL и Мастер Настройки v3.0)
Дважды кликни **`Setup-VIctory.cmd`** *(если появится Windows SmartScreen — «Подробнее» → «Выполнить в любом случае»)*:
1. Автоматически скачаются официальные библиотеки Microsoft, NVIDIA и AMD (~122 МБ с проверкой подписи и SHA-256): **D3D12 Agility SDK**, **NVIDIA DLSS / Streamline**, **AMD FidelityFX FSR 3**.
2. Откроется **новый мастер настройки v3.0** (автоматически на русском или английском с переключателем **RU / EN** прямо в окне), где можно выбрать один из двух режимов:
   - **✅ Вариант 1 — Оригинальный профиль создателя *(Рекомендуется / проверено автором)*:** выставляет точную конфигурацию автора репозитория (RTX 3060 12 GB + R5 5600X + 32 GB RAM) — и в меню `F1` (`victory-settings.txt`), и в движковых флагах `.cmd` (`user-overrides.txt`).
   - **🧪 Вариант 2 — Рекомендованные настройки под твой ПК *(Экспериментально)*:** детально подбирает под твоё железо (GPU/VRAM/ReBAR/CPU/RAM/диск/монитор) **и настройки `F1`**, **и движковые флаги `.cmd`** (`VICTORY_LS_SUBRENDER`, `VICTORY_STREAM_POOL_MB`, `VICTORY_DSTORAGE_WORKERS`, защитные флаги AMD и т.д.). Режим честно помечен как **экспериментальный** (на непроверенных конфигурациях может потребоваться подстройка).
   - **🔄 Всё можно вернуть как было в любой момент!** *(Просто снова открой `Setup-VIctory.cmd` или `Setup-VIctory.cmd --tune-only` и выбери **«Вернуть профиль создателя»** — старые конфиги автоматически сохраняются в `.bak`.)*

### 🔥 Шаг 3 — ОБЯЗАТЕЛЬНО запусти `Warm-Shaders.cmd` (1 раз!)
> [!WARNING]
> **НЕ пропускай `Warm-Shaders.cmd`!**
> - В v3.0 компиляция шейдеров **ускорена почти в 2 раза (`−48%`)**, поэтому прогрев пройдёт намного быстрее, чем раньше.
> - **Без прогрева игра будет жёстко лагать и фризить**, пока шейдеры компилируются прямо во время игры!
> - Прогресс сохраняется: в любой момент можно нажать `Ctrl+C` и продолжить позже (готовые шейдеры пропускаются). После прогрева каждый старт игры занимает **~10 секунд**!

Дважды кликни **`Warm-Shaders.cmd`** и дождись завершения.

### 💾 Шаг 4 — Используй сохранение уже после пролога *(Рекомендуется)*
> [!TIP]
> **Совет:** настоятельно рекомендуется использовать **сохранение уже после пролога** — в открытом мире после пролога игра идёт максимально стабильно и плавно.
> - Папка сохранений: `%LOCALAPPDATA%\VIctory\data\7952987A\saves` (также можно импортировать через **`F1` → `IMPORT SAVE`** прямо в игре).

### ▶ Шаг 5 — Запускай `Play-VIctory.cmd`!
Дважды кликни **`Play-VIctory.cmd`**:
- **`F1`** — **живое меню Hydra:** DLSS, Frame Generation (FSR 3 / DLSS `2×`–`6×`, при включении `ASYNC_SUBMIT=1` активируется автоматически), **экспериментальный рейтрейсинг (`DXR 1.1`)**, Reflex, пресеты графики + `[ UNDO PRESET ]`, чувствительность мыши и раскладка.
- **`F3`** — **панель статистики S16:** циклично переключает **Компакт → Полная → Выкл** (FPS, время кадра, `LIMIT: GPU / CPU / SHADERS`, VRAM/STRM/FREEH).
- **Геймпад / Клавиатура-мышь:** иконки подсказок автоматически переключаются на лету!

---

## 🌟 Экспериментальный рейтрейсинг (`DXR 1.1`)

По умолчанию аппаратный рейтрейсинг **ВЫКЛЮЧЕН** — игра даёт стабильные 25+ FPS, чистую воду и отражения без фиолетовых блёсток.
- Чтобы попробовать: **`F1` → `EXPERIMENTAL` → `HARDWARE RAY TRACING` → `ON` → `SAVE AND RESTART NOW`**.
- Требует видеокарту с DXR 1.1 (рекомендуется **RTX 3060 12 ГБ / RTX 40xx / RTX 50xx** с DLSS Performance + Frame Gen).
- Кэш для `RT=ON` собирается лениво (~1–2 мин при первом включении) и **не ломает кэш `RT=OFF`** — при выключении возврат мгновенный (~10 с).

---

<a id="build-from-source"></a>
## 🛠 Самостоятельная сборка из исходников (для разработчиков)

Если хочешь скомпилировать `victory.exe` самостоятельно:
1. Установи **[Git for Windows](https://git-scm.com/download/win)**, **[Rust (`rustup.rs`)](https://rustup.rs/)** (версия подхватится из `rust-toolchain.toml`, быстрая линковка через `rust-lld.exe` уже прописана в `.cargo/config.toml`) и **[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)** с компонентами **«Разработка классических приложений на C++»** и **Windows 10/11 SDK** (нужен `dxc.exe` для компиляции 21 HLSL-замены и C++17 D3D12MA).
2. Выполни в PowerShell:
```powershell
git clone https://github.com/ToLIManl/VIctory-Hydra.git
cd VIctory-Hydra
cargo build --release --bin victory
Copy-Item target\release\victory.exe .\victory.exe
.\Setup-VIctory.cmd
.\Warm-Shaders.cmd
.\Play-VIctory.cmd
```

---

## 🐞 Проблемы и баг-репорты

- Если автонастройка под твоё железо сработала нестабильно — запусти **`Setup-VIctory.cmd --tune-only`** и нажми **«Вернуть профиль создателя»**.
- Для баг-репорта на GitHub просто запусти **`Collect-Diagnostics.cmd`** — скрипт сам соберёт обезличенный архив `support-bundle-*.zip` с конфигом железа и логами.
- Полезные гайды: [docs/troubleshooting.md](docs/troubleshooting.md) · [docs/windows-memory.md](docs/windows-memory.md) · [docs/dlss.md](docs/dlss.md) · [CHANGELOG.md](CHANGELOG.md).

---

<a id="credits"></a>
## 🙏 Благодарности и лицензия

Огромное спасибо всему сообществу открытых форков VIctory — полный список в **[CREDITS.md](CREDITS.md)**:
**[gamingwithhomie/larp](https://github.com/gamingwithhomie/larp)** (v1.2.0–v1.2.3 и PR `#2586`), **[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)**, **[Marvisak/VIctory](https://github.com/Marvisak/VIctory)**, **[tyr0nsur/Darner](https://github.com/tyr0nsur/Darner)**, **Portheon Leonida Edition**, **cool_fox**, **VIctory-NVIDIA / HWRT** и **AMD D3D12MemoryAllocator**.

Лицензия: **GPL-3.0-or-later** ([LICENSE](LICENSE)).
