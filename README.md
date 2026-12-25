# cs_grind_os

Локальная **CLI + TUI**-система для 30-дневного цикла развития игрока CS2: 250 DM-киллов в день
(7 500 за цикл), 3–5 соревновательных матчей в день, агрессивные энтри-дуэли, стабильность,
разбор ошибок и защита от выгорания.

- **Никаких платных API и облаков.** Данные лежат в `./data/`: SQLite (`rusqlite` со встроенным
  `sqlite3`), плюс импорт/экспорт JSON и CSV.
- **Офлайн-первый подход.** Приложение полностью работает без сети — на сохранённых снимках
  CYBERSHOKE и выгрузках FACEIT. Сеть нужна только для необязательного `sync`.
- **Профиль — параметр.** Любой аккаунт задаётся ником, ссылкой на профиль или SteamID64;
  профилей может быть несколько, активный переключается командой `profile use`.
- **Без буфера обмена.** Приложение нигде не читает и не пишет системный буфер обмена
  и не требует его для работы.
- **Низкая нагрузка.** Нет фоновых потоков, кроме одного короткого сетевого запроса во время
  `sync`; TUI перерисовывается по событию клавиатуры/раз в 500 мс и спокойно живёт рядом с CS2.

Что внутри: нарезка сессий CYBERSHOKE по простою, дневные цели DM, учёт FACEIT-матчей с
таймзоной и границей игрового дня, полная энтри-статистика T/CT, разбор демо с
`demo_gototick`, база ошибок по категориям, детерминированные правила тренера, сон и
напоминания о паузах, экспорт отчётов и бэкапы.

---

## Содержание

1. [Быстрый старт (Windows 11)](#быстрый-старт-windows-11)
2. [Первый тренировочный день](#первый-тренировочный-день)
3. [Профили: CYBERSHOKE и FACEIT](#профили-cybershoke-и-faceit)
4. [Снимки и выгрузки (офлайн-импорт)](#снимки-и-выгрузки-офлайн-импорт)
5. [Справочник CLI](#справочник-cli)
6. [TUI](#tui)
7. [Формулы метрик](#формулы-метрик)
8. [Правила тренера](#правила-тренера)
9. [Данные и бэкапы](#данные-и-бэкапы)
10. [Проверка без своих данных (сэмплы)](#проверка-без-своих-данных-сэмплы)
11. [Тесты](#тесты)
12. [Диагностика проблем](#диагностика-проблем)

---

## Быстрый старт (Windows 11)

### 1. Что поставить один раз

1. **Rust (MSVC toolchain), версия 1.77 или новее** — <https://rustup.rs>
   Установщик `rustup-init.exe` спросит про инструменты; примите вариант
   `x86_64-pc-windows-msvc` и «Install the default toolchain».
2. **Visual Studio C++ Build Tools** — нужны для компиляции `sqlite3` (крейт `rusqlite`
   собирает SQLite из исходников, поэтому отдельный SQLite ставить не нужно).
   Вариант проще: «Build Tools for Visual Studio» → рабочая нагрузка
   «Разработка классических приложений на C++» (C++ Build Tools + Windows 10/11 SDK).
   `rustup` обычно предлагает поставить это автоматически.
3. Проверьте, что всё видно в консоли:

```powershell
rustc --version
cargo --version
```

### 2. Сборка

```powershell
cd путь\к\cs2log
cargo build --release
```

Первый билд долгий (5–15 минут): компилируются `rustls`, `sqlite3`, `scraper`, `ratatui`.
Дальше — секунды. Готовый файл: `target\release\cs_grind_os.exe`.

### 3. Запуск

```powershell
# из каталога проекта
cargo run --release -- init

# или готовым бинарником
.\target\release\cs_grind_os.exe init
```

Все данные создаются рядом с рабочим каталогом в `./data/`:

```
data/
  cs_grind_os.sqlite3          база (WAL)
  backups/                     автоматические и ручные бэкапы
  exports/                     отчёты text/markdown/json/csv
```

> Запускайте приложение **из одной и той же папки**: `./data/` привязан к текущему каталогу.

---

## Первый тренировочный день

```powershell
# 1. Инициализация цикла (дата старта = сегодняшний игровой день)
cs_grind_os init

# 2. Профили (ник, ссылка или SteamID64 — на выбор)
cs_grind_os profile add cybershoke example_player
cs_grind_os profile add faceit https://www.faceit.com/ru/players/example_player

# 3. Данные: сеть или офлайн-снимок
cs_grind_os sync cybershoke
cs_grind_os sync faceit --limit 20
#    если сети нет / вёрстка изменилась:
cs_grind_os import cybershoke samples\cybershoke_snapshot.json --default-mode "DM PRO"
cs_grind_os import faceit samples\faceit_export.json

# 4. Сон и сенса — один раз в день
cs_grind_os sleep add --bed 23:30 --wake 07:10 --wellbeing 4
cs_grind_os config set-sens 800 1.05

# 5. Что делать сегодня
cs_grind_os day          # отчёт дня + план
cs_grind_os coach        # задача на сессию, разминка, лимит каток, анти-тильт
cs_grind_os tui          # интерактивный режим
```

Вечером после игры:

```powershell
cs_grind_os sync cybershoke      # или import cybershoke <снимок>
cs_grind_os sync faceit          # или import faceit <выгрузка>
cs_grind_os demo import samples\demo_mirage.json --player example_player --save-mistakes
cs_grind_os mistake add dry_peek --map Mirage --note "вышел на A без флешки"
cs_grind_os stats --days 7 --week
cs_grind_os export --format markdown --scope week
cs_grind_os backup
```

---

## Профили: CYBERSHOKE и FACEIT

Профиль — это **параметр**, а не константа внутри кода. Поддерживается любой текущий и будущий
аккаунт; профилей может быть сколько угодно, но **активным на каждой платформе может быть только
один** (так данные не смешиваются).

```powershell
cs_grind_os profile add cybershoke <ник | URL | SteamID64>
cs_grind_os profile add faceit     <ник | URL профиля>
cs_grind_os profile list
cs_grind_os profile use cybershoke another_nick
cs_grind_os profile use faceit     another_nick
```

* **CYBERSHOKE.** Ник → `https://cybershoke.net/user/<ник>`, ссылка на профиль — как есть,
  17-значный SteamID64 — тоже принимается. Публичная страница статистики парсится напрямую
  (JSON, встроенный JSON и HTML-таблицы/карточки).
* **FACEIT.** Три бесплатных пути, по приоритету:
  1. **офлайн-выгрузка** (`import faceit <файл.json|.csv>`) — полный набор полей, включая
     энтри-статистику;
  2. **бесплатный ключ** из переменной окружения `FACEIT_API_KEY` (ключ бесплатный,
     выдаётся на open.faceit.com) — `sync faceit` получает историю матчей и их статистику;
  3. **публичная страница** без ключа — что видно в браузере, без энтри-статистики;
     длительность матча оценивается по числу раундов и помечается `public_estimate`.

```powershell
# необязательный бесплатный ключ (в файлы и БД не попадает)
$env:FACEIT_API_KEY = "ваш-бесплатный-ключ"
cs_grind_os sync faceit --limit 30
```

Ключ читается только из окружения и никогда не пишется на диск.

---

## Снимки и выгрузки (офлайн-импорт)

### CYBERSHOKE: `import cybershoke <файл>`

Принимаются:

* **JSON-снимок** (рекомендуемый и стабильный формат):

  ```json
  {
    "profile": { "handle": "example_player", "steam_id": "76561198000000000" },
    "fetched_at": "2026-01-10T20:30:00Z",
    "activities": [
      {
        "started_at": "2026-01-10T13:00:00Z",
        "ended_at": "2026-01-10T13:45:00Z",
        "mode": "DM PRO",
        "map": "de_mirage",
        "server": "dm-eu-1",
        "kills": 190, "deaths": 131, "assists": 4,
        "headshots": 96, "damage": 21300,
        "weapon_kills": { "ak47": 74, "m4a4": 38, "awp": 17, "deagle": 14, "pistols": 26 }
      }
    ]
  }
  ```

  Также подходит массив активностей или объект с массивом в `activities` / `sessions` /
  `matches` / `data` / `items`. Ключи понимают синонимы (`start`/`started_at`, `k`/`kills`,
  `hs`/`headshots`), а русские заголовки таблиц нормализуются.

* **HTML-страница**, сохранённая из браузера (`Ctrl+S` → «Только HTML»): если на странице есть
  встроенный JSON — он используется, иначе разбираются карточки с `data-*` и таблицы.

Полный пример: [`samples/cybershoke_snapshot.json`](samples/cybershoke_snapshot.json).
Если в снимке нет режима, он подставляется флагом
`--default-mode "DM PRO"` (DM, DM PRO, HSDM, Pistol DM, Retake, KZ, Bhop, Surf, AWP).

### FACEIT: `import faceit <файл>`

Принимаются **JSON** и **CSV**:

* JSON: массив матчей, объект с массивом (`items`/`matches`/`history`/`data`), ответы
  `open.faceit.com/data/v4` (`/history` и `/matches/<id>/stats`) — парсер сам находит
  объекты матчей по времени, карте и киллам;
* CSV: колонки `match_id/date/map/result/kills/deaths/...` (порядок и лишние колонки не важны,
  заголовки можно писать по-русски).

Энтри-статистика берётся из вложенного объекта:

```json
"entry": {
  "t":  { "attempts": 5, "kills": 3, "first_deaths": 2, "trades": 1 },
  "ct": { "attempts": 4, "kills": 2, "first_deaths": 2, "trades": 2 }
}
```

или из плоских полей `entry_attempts_t`, `entry_kills_t`, `entry_first_deaths_t`,
`entry_trades_t` (и `_ct`). Полный пример: [`samples/faceit_export.json`](samples/faceit_export.json).

### Демо: `demo import <файл.json> --player <ник>`

Формат `cs_grind_os.demo.v1` — тики считаются от начала раунда:

```json
{
  "schema": "cs_grind_os.demo.v1",
  "match_ref": "1-sample-0001",
  "map": "de_mirage",
  "player": "example_player",
  "tick_rate": 64,
  "rounds": [{ "round": 1, "winner": "CT", "player_side": "T" }],
  "events": [
    { "round": 1, "tick": 640, "type": "death", "attacker": "enemy",
      "victim": "example_player", "weapon": "AK-47", "seconds_into_round": 10.0 }
  ]
}
```

Генерируются строки `demo_gototick <тик>` для **первых 30 секунд потерянных раундов, где смерть
не разменяли** (окно настраивается `--window`, выигранные раунды добавляются `--all-rounds`).
Пример: [`samples/demo_mirage.json`](samples/demo_mirage.json) → два тика (`640` и `1000`).

> Ни один шаг не требует буфера обмена: команды печатаются в консоль, их можно переписать
> в консоль CS2 вручную или через `exec`-файл, созданный вами.

---

## Справочник CLI

`cs_grind_os --help` и `cs_grind_os <команда> --help` показывают те же ключи с описаниями.

### Инициализация и цикл

| Команда | Что делает |
|---|---|
| `init [--start YYYY-MM-DD] [--days 30] [--target 7500] [--force]` | создаёт `./data/`, схему БД и 30-дневный цикл; `--force` перезапускает цикл с новой датой |

### Профили

| Команда | Что делает |
|---|---|
| `profile add <cybershoke\|faceit> <ник\|URL\|SteamID64> [--name ...] [--steam-id ...]` | привязывает профиль |
| `profile use <cybershoke\|faceit> <ник>` | переключает активный профиль платформы |
| `profile list [--platform cybershoke\|faceit]` | список профилей |

### Синхронизация (бесплатные публичные страницы)

| Команда | Что делает |
|---|---|
| `sync cybershoke` | скачивает публичную страницу активного профиля, сохраняет снимок и активности |
| `sync faceit [--limit 20]` | история матчей через бесплатный `FACEIT_API_KEY` или публичную страницу |

### Офлайн-импорт

| Команда | Что делает |
|---|---|
| `import cybershoke <файл.json\|.html> [--default-mode "DM PRO"]` | снимок → активности |
| `import faceit <файл.json\|.csv>` | выгрузка → матчи |
| `demo import <файл.json> [--player ник] [--window 30] [--lost-only/--all-rounds] [--limit 20] [--save-mistakes] [--date YYYY-MM-DD]` | демо → события, тики и предложенные ошибки |
| `demo ticks [--id N] [--file путь] [--player ник] [--window 30] [--lost-only/--all-rounds] [--limit 30]` | только `demo_gototick`-строки |

### День, разминка, матчи

| Команда | Что делает |
|---|---|
| `day [--date YYYY-MM-DD] [--format text\|markdown\|json\|csv]` | отчёт дня и план |
| `warmup add --kills N [--date ...] [--note ...]` | ручная корректировка разминки дня |
| `match add --start "YYYY-MM-DD HH:MM" --map Mirage --kills 24 --deaths 17 [...]` | ручной матч |
| `match list [--limit 10] [--date YYYY-MM-DD]` | последние матчи |
| `match tag <match_id> <focused\|autopilot\|tired\|tilted>` | тег состояния матча |

`match add` принимает: `--id`, `--start`, `--end`/`--minutes`, `--map`, `--score`, `--result`,
`--kills`, `--deaths`, `--assists`, `--damage`, `--rounds`, `--headshots`,
`--multi-2k/--multi-3k/--multi-4k/--multi-5k`, `--entry-t "5,3,2,1"`, `--entry-ct "4,2,2,2"`,
`--side T|CT`, `--elo-before`, `--elo-after`, `--state`.

### Ошибки

| Команда | Что делает |
|---|---|
| `mistake add <категория> [--map ...] [--round N] [--tick N] [--match ...] [--note ...] [--date ...]` | запись ошибки |
| `mistake fix <id>` | отметить исправленной |
| `mistake top [--days 7] [--limit 3]` | топ повторяющихся ошибок |

Категории: `early_fire`, `spray_high`, `freeze_after_entry`, `dry_peek`, `close_range_panic`,
`tilt_repeak`.

### Аналитика и тренер

| Команда | Что делает |
|---|---|
| `stats [--days 7] [--week] [--json]` | окна «сегодня / 7 дней / предыдущие 7 дней / 30 матчей / цикл», спад, влияние наигрыша, недельный чек-ин |
| `coach [--json]` | задача на сессию, длина разминки, лимит каток, анти-тильт, проверка сенсы |

### Конфигурация, сон, экспорт

| Команда | Что делает |
|---|---|
| `config set-sens <dpi> <sens> [--note ...] [--date ...]` | фиксирует DPI/sens/eDPI на день |
| `config set-tz <зона\|UTC+5\|+05:00> [--boundary-hour 4]` | часовой пояс и граница игрового дня |
| `config set <ключ> <значение>` / `config get <ключ>` / `config show` | остальные настройки |
| `sleep add --bed 23:30 --wake 07:10 [--date ...] [--wellbeing 1-5] [--note ...]` | ночь сна (местное время) |
| `sleep list [--days 7]` | последние ночи |
| `export [--format text\|markdown\|json\|csv] [--scope day\|week\|matches\|cycle] [--out DIR]` | отчёт + CSV/JSON матчей, CSV сессий, JSON профилей |
| `backup [--reason manual]` | резервная копия базы в `data/backups/` |
| `tui` | интерактивный режим |

Основные ключи конфига (`config set`): `timezone_name`, `day_boundary_hour` (0–23),
`idle_threshold_minutes` (5–240, по умолчанию 30), `daily_dm_target` (250),
`daily_match_min` (3), `daily_match_max` (5), `session_reminder_minutes` (по умолчанию 180),
`http_timeout_secs`, `http_retries`, `rate_limit_ms`.

---

## TUI

`cs_grind_os tui`

| Клавиша | Действие |
|---|---|
| `1`…`6` | вкладки (Обзор, CYBERSHOKE, FACEIT, Карты/энтри, Ошибки/демо, Профили/отчёты) |
| `Tab` / `Shift+Tab`, `←` / `→` | следующая / предыдущая вкладка |
| `↑` / `↓`, `j` / `k` | перемещение по списку |
| `f` | фильтр матчей FACEIT (все / победы / поражения / тильт) |
| `e` | экспорт Markdown-отчёта дня в `data/exports` |
| `b` | резервная копия базы |
| `r` | перечитать данные |
| `p` / `Shift+P` | подсказка по командам профилей / импорта |
| `q` / `Esc` | выход |

Никакие клавиши numpad и Print Screen не используются — только цифровой ряд, стрелки,
`Tab` и латиница. TUI не блокирует БД: данные читаются при старте и по `r`, между
перерисовками процесс спит (`poll` с таймаутом 500 мс).

---

## Формулы метрик

`AVG` — всегда **средние киллы за матч**, а не за месяц.

| Метрика | Формула |
|---|---|
| K/D | киллы / смерти |
| KPR | киллы / раунды |
| DPR | смерти / раунды |
| ADR | урон / раунды |
| HS% | хедшоты / киллы × 100 |
| Entry Diff | энтри-убийства − первые смерти |
| Entry Success% | энтри-убийства / (энтри-убийства + первые смерти) × 100 |
| Entry Attempt% | попытки энтри / раунды × 100 |
| EK/R | энтри-убийства / раунды |
| Traded Death% | размены / первые смерти × 100 |
| Multi-kill Impact | (2k + 3k + 4k + 5k) / раунды × 100 |
| Полная разминка | ≥ 150 DM-киллов до первого матча дня |
| Спад (slump) | AVG < 0,85 × базовый AVG **или** ADR < 0,88 × базовый ADR (нужно ≥ 5 свежих и ≥ 10 базовых матчей) |
| Стрик | дни с выполненной целью; 1 день отдыха в календарную неделю не сбрасывает стрик; сегодняшний день не считается закрытым до 04:00 следующего |

Окна: `сегодня`, `последние 7 дней`, `предыдущие 7 дней` (сравнение), `последние 30 матчей`,
`весь цикл`.

---

## Правила тренера

План детерминированный: при одинаковых данных получается одинаковый совет. Приоритет задач:

1. повторяющаяся ошибка (≥ 2 раза за 7 дней) → соответствующее упражнение;
2. ≥ 2 AWP-сессии за неделю → `awp_flick`;
3. HS% < 42 → `first_bullet` (или `spray_pull_down`, если часто `spray_high`);
4. Entry Success < 45% при ≥ 10 попытках → `counter_strafe`;
5. признаки спада → `micro_adjust`;
6. менее 20 минут движения (KZ/Bhop/Surf) за неделю → `movement_kz`;
7. разминка не даёт прироста ADR → сокращённая разминка (150 киллов, ≤ 25 минут);
8. иначе — `micro_adjust`.

Лимит каток: 5 по умолчанию; **4**, если сон за 7 дней < 7 часов или ADR в длинные дни падает
больше чем на 6. Анти-тильт включается при двух «устал/тильт»-матчах за день или при
превышении лимита каток. Сенса: любое изменение eDPI внутри цикла — предупреждение
(мышечная память), хранится история по дням.

---

## Данные и бэкапы

```
data/cs_grind_os.sqlite3   профили, снимки, активности, матчи, разминки, ошибки,
                           вызов, сон, сенса, демо, журнал бэкапов
data/backups/              копии с меткой времени (перед миграциями и по команде)
data/exports/              отчёты и выгрузки
```

* **WAL** + `synchronous=NORMAL` — быстрая запись и безопасное чтение.
* Перед любой миграцией схемы автоматически создаётся бэкап.
* Файл БД новее приложения → приложение откажется работать и попросит обновить версию
  (данные не портятся).
* Дедупликация: повторные снимки/матчи/активности распознаются по детерминированным хешам,
  поэтому один и тот же импорт можно запускать сколько угодно раз.
* Экспорт в JSON/CSV — независимая от БД копия: `export --scope cycle`.

---

## Проверка без своих данных (сэмплы)

В репозитории лежат три файла, на которых видно всю механику:

```powershell
cs_grind_os init --start 2026-01-10
cs_grind_os profile add cybershoke example_player
cs_grind_os profile add faceit example_player
cs_grind_os import cybershoke samples\cybershoke_snapshot.json
cs_grind_os import faceit samples\faceit_export.json
cs_grind_os day --date 2026-01-10
cs_grind_os stats --days 7 --week
cs_grind_os demo import samples\demo_mirage.json --player example_player
cs_grind_os coach
cs_grind_os export --format markdown --scope week
```

Сэмплы датированы 10–11 января 2026 года — поэтому смотрите их через `day --date` или
`stats --days 60`, если сегодня другая дата. После проверки удалите `./data/` (или сделайте
`init --force --start <сегодня>`), чтобы начать с чистого листа.

---

## Тесты

```powershell
cargo test
```

Покрыто: нарезка сессий по простою и классификация, дневные цели и стрик, прогресс и прогноз,
формулы AVG/K/D/ADR/HS/энтри/разменов/мультикиллов, окна и сравнение разминки, детектор спада,
влияние длины наигрыша и сна, корреляция Пирсона, разбор демо и размены, тики `demo_gototick`,
правила тренера, разбор снимков/выгрузок, миграции и дедупликация БД, отчёты, парсинг CLI.

---

## Диагностика проблем

| Симптом | Причина и решение |
|---|---|
| `cargo build` падает на `sqlite3`/`cc` | не установлены C++ Build Tools (см. шаг 1). Поставьте «Разработка классических приложений на C++» и перезапустите консоль |
| `sync` возвращает 403/429 | сайт ограничил доступ: подождите, увеличьте `config set rate_limit_ms 3000`, либо используйте офлайн-импорт |
| «вёрстка сайта могла измениться» | сохраните страницу в браузере и выполните `import cybershoke <файл.html>`; JSON-снимок надёжнее |
| «нет активного профиля FACEIT» | `profile add faceit <ник>` — профиль должен быть активным |
| день «съезжает» на сутки | настройте `config set-tz` и `config set day_boundary_hour 4` (граница в 04:00 — типично для ночных сессий) |
| матч не импортируется | проверьте длительность (10–180 минут) и что заполнены киллы/смерти; причина отклонения печатается в консоль |
| TUI не запускается в старом терминале | нужен Windows Terminal / PowerShell 7 / conhost с поддержкой ANSI; либо работайте только через CLI |

Приложение **никогда** не отправляет ваши данные наружу: сеть используется только для GET-запросов
к публичным страницам CYBERSHOKE/FACEIT, которые вы запросили сами.

---

## Лицензия

MIT. Проект не связан с Valve, CYBERSHOKE или FACEIT; все названия принадлежат их владельцам.
