# Форматы данных

Всё, что приложение читает и пишет, описано здесь: снимки CYBERSHOKE, выгрузки FACEIT,
демо-JSON, CSV/JSON-экспорт и схема SQLite. Все JSON-примеры — рабочие файлы из `samples/`.

Общие правила:

* время — **UTC** в RFC 3339 (`2026-01-10T13:00:00Z`); также принимаются
  `YYYY-MM-DD HH:MM[:SS]`, `YYYY-MM-DD` и unix-секунды (для импорта);
* `game_day` (игровой день) вычисляется приложением: UTC → ваш часовой пояс → сдвиг
  на границу дня (`day_boundary_hour`, по умолчанию 04:00). В файлах его указывать не нужно;
* неизвестные ключи игнорируются, `_comment` можно использовать свободно;
* каждая запись валидируется; причина отклонения печатается в консоль, остальные записи
  импортируются (частичный импорт — нормальное поведение).

---

## 1. Снимок CYBERSHOKE

`import cybershoke <файл>` и `sync cybershoke` используют один и тот же парсер.

### 1.1. JSON (рекомендуется)

```json
{
  "schema": "cs_grind_os.cybershoke.v1",
  "fetched_at": "2026-01-11T16:00:00Z",
  "profile": {
    "handle": "example_player",
    "url": "https://cybershoke.net/user/example_player",
    "steam_id": "76561198000000000"
  },
  "activities": [
    {
      "started_at": "2026-01-10T13:00:00Z",
      "ended_at": "2026-01-10T13:45:00Z",
      "mode": "DM PRO",
      "map": "de_mirage",
      "server": "dm-eu-1.cybershoke.net",
      "kills": 190, "deaths": 131, "assists": 4,
      "headshots": 96, "damage": 21300,
      "weapon_kills": { "ak47": 74, "m4a4": 38, "m4a1_s": 21, "awp": 17,
                        "deagle": 14, "pistols": 26 }
    }
  ]
}
```

Три допустимые формы верхнего уровня:

| Форма | Пример |
|---|---|
| массив активностей | `[{ "started_at": ..., "kills": ... }]` |
| объект с массивом | `{ "activities": [...] }` (также `sessions`, `matches`, `data`, `items`) |
| полный снимок | `{ "profile": {...}, "fetched_at": ..., "activities": [...] }` |

### 1.2. Поля активности и синонимы

| Поле | Синонимы | Обязательное |
|---|---|---|
| начало | `started_at`, `start`, `started`, `date`, `time`, `from` | да |
| конец | `ended_at`, `ended`, `end`, `finish`, `to` | нет (иначе `started_at + duration_*`) |
| длительность | `duration_minutes`, `duration_min`, `minutes` / `duration_seconds`, `seconds` | нет |
| режим | `mode`, `game_mode`, `server_mode`, `server_type`, `type`, `режим` | нет (можно `--default-mode`) |
| карта | `map`, `map_name`, `level`, `карта` | нет |
| сервер | `server`, `server_name`, `host`, `сервер` | нет |
| киллы | `kills`, `k`, `kills_total`, `total_kills`, `убийства` | да (или смерти) |
| смерти | `deaths`, `d`, `deaths_total`, `total_deaths`, `смерти` | да (или киллы) |
| ассисты | `assists`, `a`, `ассисты` | нет |
| хедшоты | `headshots`, `hs`, `hs_count`, `хедшоты` | нет |
| урон | `damage`, `dmg`, `total_damage`, `урон` | нет |
| оружие | `weapon_kills`, `weapons`, `kills_by_weapon`, `оружие` | нет |

Плоские ключи вида `ak47_kills`, `m4a1_s_kills`, `awp_kills` тоже читаются.

Коды оружия после нормализации (`AK-47` → `ak47`, `M4A1-S` → `m4a1s`):

```
ak47, m4a4, m4a1_s, awp, galil, deagle, pistols, ssg08, sg553, aug, famas, smg, knife, grenade
```

### 1.3. Режимы

`DM`, `DM PRO`, `HSDM`, `Pistol DM`, `Retake`, `KZ`, `Bhop`, `Surf`, `AWP`.
В цель 250 DM-киллов входят `DM`, `DM PRO`, `HSDM`, `Pistol DM` и `AWP`;
`Retake`, `KZ`, `Bhop`, `Surf` учитываются как время и движение, но не как киллы цели.

### 1.4. HTML

Сохраните страницу профиля из браузера (`Ctrl+S`, «Только HTML») и передайте файл в
`import cybershoke`. Приоритет разбора: встроенный JSON (`<script>` / `data-*` атрибуты) →
карточки активности → таблицы с нормализованными заголовками (русские тоже понимаются).
HTML-путь хрупче JSON — он для случаев, когда JSON-снимка нет.

---

## 2. Выгрузка FACEIT

`import faceit <файл.json|.csv>` и `sync faceit` используют общий парсер матчей.

### 2.1. JSON

```json
{
  "player": { "nickname": "example_player", "player_id": "uuid" },
  "items": [
    {
      "match_id": "1-sample-0001",
      "started_at": "2026-01-10T14:30:00Z",
      "finished_at": "2026-01-10T15:15:00Z",
      "map": "de_mirage",
      "side_start": "T",
      "score": "13:9",
      "result": "win",
      "kills": 24, "deaths": 17, "assists": 5,
      "damage": 1980, "rounds": 22, "headshots": 11,
      "multi_2k": 3, "multi_3k": 1, "multi_4k": 0, "multi_5k": 0,
      "entry": {
        "t":  { "attempts": 5, "kills": 3, "first_deaths": 2, "trades": 1 },
        "ct": { "attempts": 4, "kills": 2, "first_deaths": 2, "trades": 2 }
      },
      "elo_before": 2001, "elo_after": 2026,
      "state": "focused"
    }
  ]
}
```

Парсер сам находит объекты матчей в произвольном JSON (массив, `items`/`matches`/`history`/
`data`, ответы `open.faceit.com/data/v4`), ориентируясь на наличие времени, карты и киллов
или раундов. Поэтому можно сохранить «как есть» ответ API и импортировать его.

### 2.2. Поля и синонимы

| Поле | Синонимы |
|---|---|
| id | `match_id`, `matchid`, `match_uuid`, `id`, `uuid` |
| начало | `started_at`, `startedat`, `started`, `date`, `time`, `start` |
| конец | `finished_at`, `finishedat`, `finished`, `end`, `finish` |
| длительность | `duration_seconds`, `duration`, `elapsed_seconds`, `match_duration` |
| карта | `map`, `map_name`, `mapname`, `i1` |
| сторона старта | `side`, `side_start`, `starting_side`, `team_side` |
| счёт | `score`, `final_score`, `score1`, `result_score` |
| исход | `outcome`, `result`, `win`, `result_string`, `won`, `исход` |
| киллы/смерти/ассисты | `kills`, `deaths`, `assists` (+ `k`, `d`, `a`, `*_total`) |
| урон / ADR | `damage`, `total_damage`, `dmg` / `adr` (пересчитывается в урон) |
| раунды | `rounds`, `rounds_count`, `rounds_played`, `total_rounds` |
| хедшоты | `headshots`, `hs`, `headshots_count` |
| мультикиллы | `multi_2k`/`2k`/`double_kills`, `multi_3k`/`3k`, `multi_4k`/`4k`, `multi_5k`/`5k` |
| Эло | `elo_before`/`elo_prev`/`last_elo`, `elo_after`/`elo`/`new_elo` |
| состояние | `state`, `mood`, `tag` |
| энтри (вложенно) | `entry`, `entries`, `entry_stats`, `first_kills` → `t`/`ct` |
| энтри (плоско) | `entry_attempts_t`, `entry_kills_t`, `entry_first_deaths_t`, `entry_trades_t` (+ `_ct`) |

Если исход не указан, он выводится из счёта (`13:9` → победа). Карта нормализуется
(`de_mirage` → `Mirage`). Матч отклоняется, если длительность вне 10–180 минут, киллов или
смертей больше 300, хедшотов больше трёх киллов, либо энтри-убийств больше попыток.

### 2.3. CSV

Заголовок обязателен; порядок колонок и лишние колонки не важны, регистр не важен.
Минимально нужны: время начала, карта, киллы, смерти. Понимаются те же синонимы, что и в JSON.

```csv
date,map,result,kills,deaths,assists,rounds,headshots,adr,elo_before,elo_after
2026-01-10T14:30:00Z,Mirage,win,24,17,5,22,11,90,2001,2026
```

---

## 3. Демо-JSON (`cs_grind_os.demo.v1`)

```json
{
  "schema": "cs_grind_os.demo.v1",
  "match_ref": "1-sample-0001",
  "map": "de_mirage",
  "player": "example_player",
  "tick_rate": 64,
  "rounds": [
    { "round": 1, "winner": "CT", "player_side": "T", "reason": "elimination" }
  ],
  "events": [
    { "round": 1, "tick": 640, "type": "death", "attacker": "enemy_alpha",
      "victim": "example_player", "weapon": "AK-47", "damage": 100,
      "seconds_into_round": 10.0, "position": [-310.0, 240.5, 64.0] }
  ]
}
```

| Поле события | Синонимы | Обязательное |
|---|---|---|
| раунд | `round`, `round_number`, `round_no`, `rnd` | да (≥ 1) |
| тик | `tick`, `game_tick`, `t` | да (≥ 0) |
| тип | `type`, `event`, `event_type`, `kind` | нет (по умолчанию `kill`) |
| атакующий | `attacker`, `killer`, `player`, `src` | нужен хотя бы один из двух |
| жертва | `victim`, `target`, `dead`, `dst` | нужен хотя бы один из двух |
| оружие | `weapon`, `gun`, `weapon_name` | нет |
| урон | `damage`, `dmg`, `health_damage` | нет |
| позиция | `position`, `pos`, `origin`, `coordinates` (`[x,y,z]`, `{x,y,z}` или `"x,y,z"`) | нет |
| размен | `traded`, `is_traded`, `trade` | нет |
| секунды от начала раунда | `seconds_into_round`, `seconds`, `time`, `round_time` | нет (иначе `tick / tick_rate`) |

Типы событий: `kill`, `death`, `assist`, `trade`, `entry`, `utility`, `damage`.

Логика тиков (`demo ticks`):

1. берутся раунды, в которых игрок умер в первые `--window` секунд (по умолчанию 30);
2. смерть считается разменянной, если стоит флаг `traded` или убийцу убили в течение
   5 секунд после смерти (не самим игроком);
3. при `lost_only` (поведение по умолчанию, флаг `--lost-only` задаёт его явно) раунды,
   где сторона игрока победила, пропускаются; `--all-rounds` отключает этот фильтр;
4. результат — строки `demo_gototick <тик>`, отсортированные по раунду и тику,
   ограниченные `--limit`.

---

## 4. Экспорт

`export --format <text|markdown|json|csv> --scope <day|week|matches|cycle> [--out DIR]`
создаёт в `data/exports/` (или в `--out`):

| Файл | Содержимое |
|---|---|
| `cs_grind_<scope>_<игровой день>_<метка>.<ext>` | отчёт выбранного периода |
| `cs_grind_matches_<метка>.csv` | до 200 последних матчей FACEIT |
| `cs_grind_matches_<метка>.json` | те же матчи в JSON (полный набор полей) |
| `cs_grind_sessions_<метка>.csv` | сессии CYBERSHOKE с локальным временем |
| `cs_grind_profiles_<метка>.json` | профили, часовой пояс, сенса, бэкапы, версия схемы |

CSV пишется с заголовком и разделителем `,`; текст в UTF-8.

---

## 5. Схема SQLite

Файл: `data/cs_grind_os.sqlite3`, `PRAGMA user_version` = **2**.
Прагмы: `foreign_keys=ON`, `journal_mode=WAL`, `synchronous=NORMAL`, `temp_store=MEMORY`,
`busy_timeout`.

| Таблица | Назначение | Ключевая защита от дублей |
|---|---|---|
| `schema_meta` | служебные метаданные схемы | `key` |
| `config` | настройки (`key`/`value`) | `key` |
| `profiles` | платформы, ники, url, steam_id, активность | `UNIQUE(platform, handle)` |
| `cybershoke_snapshots` | исходные снимки (payload целиком) | `payload_hash UNIQUE` |
| `cs_activities` | активности DM/Retake/KZ/… | `dedupe_hash UNIQUE` |
| `faceit_matches` | матчи, энтри T/CT, Эло, состояние | `dedupe_hash UNIQUE` |
| `warmups` | разминки дня (ручные и авто) | `UNIQUE(profile_id, game_day, source)` |
| `mistakes` | ошибки по категориям (+`demo_id` после v2) | — |
| `challenge` | 30-дневный цикл (одна строка `id = 1`) | `CHECK(id = 1)` |
| `sleep_logs` | сон: отбой/подъём/самочувствие | — |
| `sens_log` | DPI/sens/eDPI по дням | `game_day UNIQUE` |
| `demo_files` | импортированные демо, раунды в `rounds_json` | `demo_hash UNIQUE` |
| `demo_events` | события демо (каскадное удаление) | — |
| `backup_log` | журнал резервных копий | — |

Индексы: `cs_activities(profile_id, started_at)`, `faceit_matches(profile_id, started_at)`,
`demo_events(demo_id, round, tick)`, `mistakes(game_day)`, `warmups(game_day)`,
`sleep_logs(game_day)`.

### Бэкапы

* перед применением миграции — автоматически;
* `backup [--reason <метка>]` — вручную;
* файлы: `data/backups/cs_grind_os_<метка>-<причина>.sqlite3`
  (например `cs_grind_os_20260110-231500-before-migration-v1.sqlite3`),
  каждая запись дублируется в `backup_log`.

Если файл БД имеет `user_version` больше поддерживаемой, приложение не станет его трогать и
попросит обновить версию — это защита от порчи данных старой сборкой.
