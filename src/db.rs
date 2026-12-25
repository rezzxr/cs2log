//! Хранилище приложения: SQLite (`rusqlite`, фича `bundled`).
//!
//! * схема создаётся миграциями с версионированием (`PRAGMA user_version`);
//! * перед миграцией существующей БД автоматически делается резервная копия
//!   в `./data/backups/`;
//! * все пакетные вставки идут в транзакциях и дедуплицируются по
//!   детерминированному ключу (матчи FACEIT — по `match_id`, активности
//!   CYBERSHOKE — по времени/режиму/счётчикам, демо — по хэшу файла);
//! * никаких `unwrap()` на данных из файлов/сети: только `Result<_, AppError>`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::error::{AppError, AppResult};
use crate::models::{
    fmt_day, fmt_ts, parse_day, parse_timestamp, Challenge, Config, CsActivity, CsMode, DemoEvent,
    DemoEventType, DemoFile, DemoRoundInfo, EntryStats, FaceitMatch, GameClock, MatchOutcome,
    MatchState, Mistake, MistakeCategory, Platform, Profile, SensEntry, Side, SleepLog,
    WarmupSample, WarmupSource,
};

/// Текущая версия схемы БД.
pub const CURRENT_SCHEMA_VERSION: i64 = 2;

/// Имя файла БД по умолчанию.
pub const DB_FILE_NAME: &str = "cs_grind_os.sqlite3";

/// Каталог данных (по умолчанию `./data`, переопределяется `CS_GRIND_DATA_DIR`).
pub fn data_dir() -> PathBuf {
    match std::env::var("CS_GRIND_DATA_DIR") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => PathBuf::from("data"),
    }
}

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

/// Миграции применяются по порядку; каждая — в отдельной транзакции.
const MIGRATIONS: [Migration; 2] = [
    Migration {
        version: 1,
        name: "core",
        sql: r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS config (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS profiles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    platform TEXT NOT NULL,
    handle TEXT NOT NULL,
    url TEXT NOT NULL DEFAULT '',
    steam_id TEXT,
    display_name TEXT,
    created_at TEXT NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 0,
    UNIQUE(platform, handle)
);
CREATE TABLE IF NOT EXISTS cybershoke_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    fetched_at TEXT NOT NULL,
    source TEXT NOT NULL,
    format TEXT NOT NULL,
    payload TEXT NOT NULL,
    payload_hash TEXT NOT NULL UNIQUE,
    activity_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS cs_activities (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    snapshot_id INTEGER,
    started_at TEXT NOT NULL,
    ended_at TEXT NOT NULL,
    game_day TEXT NOT NULL,
    mode TEXT NOT NULL,
    map TEXT NOT NULL DEFAULT '',
    server TEXT NOT NULL DEFAULT '',
    kills INTEGER NOT NULL DEFAULT 0,
    deaths INTEGER NOT NULL DEFAULT 0,
    assists INTEGER NOT NULL DEFAULT 0,
    headshots INTEGER NOT NULL DEFAULT 0,
    damage INTEGER NOT NULL DEFAULT 0,
    weapon_kills TEXT NOT NULL DEFAULT '{}',
    dedupe_hash TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS faceit_matches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    match_id TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    game_day TEXT NOT NULL,
    map TEXT NOT NULL DEFAULT '',
    side_start TEXT NOT NULL DEFAULT 'T',
    score TEXT NOT NULL DEFAULT '',
    outcome TEXT NOT NULL DEFAULT 'draw',
    kills INTEGER NOT NULL DEFAULT 0,
    assists INTEGER NOT NULL DEFAULT 0,
    deaths INTEGER NOT NULL DEFAULT 0,
    damage INTEGER NOT NULL DEFAULT 0,
    rounds INTEGER NOT NULL DEFAULT 0,
    headshots INTEGER NOT NULL DEFAULT 0,
    multi_2k INTEGER NOT NULL DEFAULT 0,
    multi_3k INTEGER NOT NULL DEFAULT 0,
    multi_4k INTEGER NOT NULL DEFAULT 0,
    multi_5k INTEGER NOT NULL DEFAULT 0,
    entry_attempts_t INTEGER NOT NULL DEFAULT 0,
    entry_kills_t INTEGER NOT NULL DEFAULT 0,
    entry_first_deaths_t INTEGER NOT NULL DEFAULT 0,
    entry_trades_t INTEGER NOT NULL DEFAULT 0,
    entry_attempts_ct INTEGER NOT NULL DEFAULT 0,
    entry_kills_ct INTEGER NOT NULL DEFAULT 0,
    entry_first_deaths_ct INTEGER NOT NULL DEFAULT 0,
    entry_trades_ct INTEGER NOT NULL DEFAULT 0,
    elo_before INTEGER,
    elo_after INTEGER,
    state TEXT NOT NULL DEFAULT 'focused',
    source TEXT NOT NULL DEFAULT 'import',
    dedupe_hash TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS warmups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    game_day TEXT NOT NULL,
    kills INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    UNIQUE(profile_id, game_day, source)
);
CREATE TABLE IF NOT EXISTS mistakes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    game_day TEXT NOT NULL,
    created_at TEXT NOT NULL,
    category TEXT NOT NULL,
    map TEXT NOT NULL DEFAULT '',
    round_no INTEGER,
    tick INTEGER,
    match_ref TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL DEFAULT '',
    fixed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS challenge (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    started_on TEXT NOT NULL,
    days INTEGER NOT NULL,
    target_kills INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cs_act_profile_day ON cs_activities(profile_id, started_at);
CREATE INDEX IF NOT EXISTS idx_faceit_profile_day ON faceit_matches(profile_id, started_at);
"#,
    },
    Migration {
        version: 2,
        name: "recovery_demo_backups",
        sql: r#"
CREATE TABLE IF NOT EXISTS sleep_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    game_day TEXT NOT NULL,
    bed_at TEXT NOT NULL,
    wake_at TEXT NOT NULL,
    duration_minutes INTEGER NOT NULL DEFAULT 0,
    wellbeing INTEGER NOT NULL DEFAULT 3,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sens_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    game_day TEXT NOT NULL UNIQUE,
    dpi INTEGER NOT NULL,
    sens REAL NOT NULL,
    edpi REAL NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS demo_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    match_ref TEXT NOT NULL,
    map TEXT NOT NULL DEFAULT '',
    player TEXT,
    tick_rate INTEGER NOT NULL DEFAULT 64,
    demo_hash TEXT NOT NULL UNIQUE,
    imported_at TEXT NOT NULL,
    event_count INTEGER NOT NULL DEFAULT 0,
    raw_path TEXT NOT NULL DEFAULT '',
    rounds_json TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS demo_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    demo_id INTEGER NOT NULL REFERENCES demo_files(id) ON DELETE CASCADE,
    round INTEGER NOT NULL,
    tick INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    attacker TEXT,
    victim TEXT,
    weapon TEXT,
    damage INTEGER,
    pos_x REAL,
    pos_y REAL,
    pos_z REAL,
    traded INTEGER NOT NULL DEFAULT 0,
    seconds_into_round REAL
);
CREATE TABLE IF NOT EXISTS backup_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at TEXT NOT NULL,
    path TEXT NOT NULL,
    reason TEXT NOT NULL
);
ALTER TABLE mistakes ADD COLUMN demo_id INTEGER;
CREATE INDEX IF NOT EXISTS idx_demo_events_demo ON demo_events(demo_id, round, tick);
CREATE INDEX IF NOT EXISTS idx_mistakes_day ON mistakes(game_day);
CREATE INDEX IF NOT EXISTS idx_warmups_day ON warmups(game_day);
CREATE INDEX IF NOT EXISTS idx_sleep_day ON sleep_logs(game_day);
"#,
    },
];

const PROFILE_COLUMNS: &str = "id, platform, handle, url, steam_id, display_name, created_at, is_active";
const ACTIVITY_COLUMNS: &str =
    "id, profile_id, started_at, ended_at, game_day, mode, map, server, kills, deaths, assists, headshots, damage, weapon_kills";
const MATCH_COLUMNS: &str = "id, profile_id, match_id, started_at, finished_at, game_day, map, side_start, score, outcome, kills, assists, deaths, damage, rounds, headshots, multi_2k, multi_3k, multi_4k, multi_5k, entry_attempts_t, entry_kills_t, entry_first_deaths_t, entry_trades_t, entry_attempts_ct, entry_kills_ct, entry_first_deaths_ct, entry_trades_ct, elo_before, elo_after, state, source, dedupe_hash";
const MISTAKE_COLUMNS: &str =
    "id, game_day, created_at, category, map, round_no, tick, match_ref, note, fixed";
const SLEEP_COLUMNS: &str =
    "id, game_day, bed_at, wake_at, duration_minutes, wellbeing, note, created_at";
const SENS_COLUMNS: &str = "id, game_day, dpi, sens, edpi, note, created_at";

/// Результат пакетного импорта.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportOutcome {
    pub inserted: usize,
    pub duplicates: usize,
    pub rejected: Vec<String>,
}

impl ImportOutcome {
    pub fn summary(&self) -> String {
        let mut text = format!("добавлено: {}, дубликатов: {}", self.inserted, self.duplicates);
        if !self.rejected.is_empty() {
            text.push_str(&format!(", отклонено: {}", self.rejected.len()));
        }
        text
    }
}

/// Счётчики содержимого БД (для TUI/отчётов).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbStats {
    pub profiles: i64,
    pub cs_snapshots: i64,
    pub cs_activities: i64,
    pub faceit_matches: i64,
    pub warmups: i64,
    pub mistakes: i64,
    pub demos: i64,
    pub sleep_logs: i64,
    pub sens_entries: i64,
}

/// Хранилище приложения.
pub struct Db {
    conn: Connection,
    path: PathBuf,
    backups_dir: PathBuf,
}

impl Db {
    /// Открыть БД в `./data/` (каталог создаётся при необходимости).
    pub fn open_default() -> AppResult<Self> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|e| AppError::io(format!("создание каталога {}", dir.display()), e))?;
        Db::open_path(dir.join(DB_FILE_NAME))
    }

    /// Открыть БД по указанному пути.
    pub fn open_path(path: impl AsRef<Path>) -> AppResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    AppError::io(format!("создание каталога {}", parent.display()), e)
                })?;
            }
        }
        let conn = Connection::open(&path)?;
        let backups_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("backups"))
            .unwrap_or_else(|| data_dir().join("backups"));
        let mut db = Db {
            conn,
            path,
            backups_dir,
        };
        db.configure_connection()?;
        db.apply_migrations()?;
        db.ensure_defaults()?;
        Ok(db)
    }

    /// БД в памяти — используется тестами и `stats --dry-run`.
    pub fn in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        let mut db = Db {
            conn,
            path: PathBuf::from(":memory:"),
            backups_dir: std::env::temp_dir(),
        };
        db.configure_connection()?;
        db.apply_migrations()?;
        db.ensure_defaults()?;
        Ok(db)
    }

    fn configure_connection(&self) -> AppResult<()> {
        self.conn.busy_timeout(Duration::from_secs(5))?;
        self.conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        )?;
        // WAL ускоряет запись и снижает блокировки; для in-memory SQLite вернёт 'memory'.
        let _mode: String = self
            .conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .unwrap_or_else(|_| "memory".to_string());
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    /// Версия схемы, записанная в файле.
    pub fn schema_version(&self) -> AppResult<i64> {
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        Ok(version)
    }

    fn apply_migrations(&mut self) -> AppResult<()> {
        let current = self.schema_version()?;
        if current > CURRENT_SCHEMA_VERSION {
            return Err(AppError::config(format!(
                "файл БД новее приложения (схема v{current}, поддерживается до v{CURRENT_SCHEMA_VERSION}). Обновите cs_grind_os", CURRENT_SCHEMA_VERSION = CURRENT_SCHEMA_VERSION
            )));
        }
        if current == CURRENT_SCHEMA_VERSION {
            return Ok(());
        }
        let is_file_db = self.path.to_string_lossy() != ":memory:" && self.path.exists();
        if current > 0 && is_file_db {
            self.backup(&format!("before-migration-v{current}"))?;
        }
        for migration in MIGRATIONS.iter().filter(|m| m.version > current) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(migration.sql)?;
            tx.execute(
                "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('schema', ?1)",
                params![format!("v{}:{}", migration.version, migration.name)],
            )?;
            tx.commit()?;
            self.conn
                .execute_batch(&format!("PRAGMA user_version = {}", migration.version))?;
        }
        Ok(())
    }

    fn ensure_defaults(&self) -> AppResult<()> {
        let cfg = Config::default();
        for (key, value) in cfg.to_pairs() {
            self.conn.execute(
                "INSERT OR IGNORE INTO config (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Конфигурация
    // -----------------------------------------------------------------------

    /// Прочитать конфиг из БД (недостающие ключи берутся из значений по умолчанию).
    pub fn load_config(&self) -> AppResult<Config> {
        let mut cfg = Config::default();
        let mut stmt = self.conn.prepare("SELECT key, value FROM config")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (key, value) = row?;
            // Неизвестные ключи (из будущих версий) просто игнорируются.
            match cfg.set_key(&key, &value) {
                Ok(()) => {}
                Err(AppError::Config(_)) | Err(AppError::Validation(_)) => {}
                Err(AppError::Timezone(_)) => {}
                Err(other) => return Err(other),
            }
        }
        Ok(cfg)
    }

    /// Сохранить весь конфиг.
    pub fn save_config(&self, cfg: &Config) -> AppResult<()> {
        for (key, value) in cfg.to_pairs() {
            self.conn.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        Ok(())
    }

    /// Установить один ключ конфига и вернуть обновлённый конфиг.
    pub fn set_config_value(&self, key: &str, value: &str) -> AppResult<Config> {
        let mut cfg = self.load_config()?;
        cfg.set_key(key, value)?;
        self.save_config(&cfg)?;
        Ok(cfg)
    }

    pub fn get_config_value(&self, key: &str) -> AppResult<Option<String>> {
        let cfg = self.load_config()?;
        Ok(cfg.get_key(key))
    }

    /// Часы игрока, собранные из конфига.
    pub fn clock(&self) -> AppResult<GameClock> {
        let cfg = self.load_config()?;
        cfg.clock()
    }

    // -----------------------------------------------------------------------
    // Профили
    // -----------------------------------------------------------------------

    /// Добавить/обновить профиль платформы и вернуть его внутренний id.
    ///
    /// Если у платформы ещё нет активного профиля — новый становится активным.
    pub fn upsert_profile(
        &self,
        platform: Platform,
        handle: &str,
        url: &str,
        steam_id: Option<&str>,
        display_name: Option<&str>,
    ) -> AppResult<i64> {
        let handle = handle.trim();
        if handle.is_empty() {
            return Err(AppError::validation(
                "профиль должен иметь никнейм, URL или SteamID64",
            ));
        }
        let now = Utc::now();
        self.conn.execute(
            "INSERT INTO profiles (platform, handle, url, steam_id, display_name, created_at, is_active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)
             ON CONFLICT(platform, handle) DO UPDATE SET
                url = CASE WHEN excluded.url <> '' THEN excluded.url ELSE profiles.url END,
                steam_id = COALESCE(excluded.steam_id, profiles.steam_id),
                display_name = COALESCE(excluded.display_name, profiles.display_name)",
            params![platform.as_str(), handle, url, steam_id, display_name, fmt_ts(now)],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM profiles WHERE platform = ?1 AND handle = ?2",
            params![platform.as_str(), handle],
            |row| row.get(0),
        )?;
        let active_exists = self.active_profile(platform)?.is_some();
        if !active_exists {
            self.set_active_profile(platform, id)?;
        }
        Ok(id)
    }

    /// Сделать профиль активным (остальные профили платформы деактивируются).
    pub fn set_active_profile(&self, platform: Platform, id: i64) -> AppResult<()> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM profiles WHERE id = ?1 AND platform = ?2",
                params![id, platform.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::not_found(format!(
                "профиль {platform} с id={id} не найден"
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE profiles SET is_active = 0 WHERE platform = ?1",
            params![platform.as_str()],
        )?;
        tx.execute(
            "UPDATE profiles SET is_active = 1 WHERE id = ?1 AND platform = ?2",
            params![id, platform.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Активировать профиль по никнейму/handle.
    pub fn activate_profile_by_handle(&self, platform: Platform, handle: &str) -> AppResult<()> {
        let normalized = handle.trim();
        let id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM profiles WHERE platform = ?1 AND (handle = ?2 COLLATE NOCASE OR display_name = ?2 COLLATE NOCASE)",
                params![platform.as_str(), normalized],
                |row| row.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.set_active_profile(platform, id),
            None => {
                let available = self.list_profiles(Some(platform))?;
                let names = if available.is_empty() {
                    "профилей нет — добавьте `profile add`".to_string()
                } else {
                    available
                        .iter()
                        .map(|p| p.handle.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                Err(AppError::not_found(format!(
                    "профиль {platform} `{normalized}` не привязан. Доступные: {names}"
                )))
            }
        }
    }

    /// Активный профиль платформы.
    pub fn active_profile(&self, platform: Platform) -> AppResult<Option<Profile>> {
        let sql = format!(
            "SELECT {PROFILE_COLUMNS} FROM profiles WHERE platform = ?1 AND is_active = 1 ORDER BY id LIMIT 1", PROFILE_COLUMNS = PROFILE_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let row = stmt
            .query_row(params![platform.as_str()], row_to_profile)
            .optional()?;
        Ok(row)
    }

    /// Список профилей (можно отфильтровать по платформе).
    pub fn list_profiles(&self, platform: Option<Platform>) -> AppResult<Vec<Profile>> {
        let mut profiles = Vec::new();
        match platform {
            Some(platform) => {
                let sql = format!(
                    "SELECT {PROFILE_COLUMNS} FROM profiles WHERE platform = ?1 ORDER BY is_active DESC, id", PROFILE_COLUMNS = PROFILE_COLUMNS
                );
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map(params![platform.as_str()], row_to_profile)?;
                for row in rows {
                    profiles.push(row?);
                }
            }
            None => {
                let sql =
                    format!("SELECT {PROFILE_COLUMNS} FROM profiles ORDER BY platform, is_active DESC, id", PROFILE_COLUMNS = PROFILE_COLUMNS);
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_profile)?;
                for row in rows {
                    profiles.push(row?);
                }
            }
        }
        Ok(profiles)
    }

    /// Активный профиль или понятная ошибка с подсказкой.
    pub fn require_active_profile(&self, platform: Platform) -> AppResult<Profile> {
        self.active_profile(platform)?.ok_or_else(|| {
            AppError::not_found(format!(
                "нет активного профиля {platform}. Добавьте: `cs_grind_os profile add {platform} <ник/URL>`"
            ))
        })
    }

    // -----------------------------------------------------------------------
    // CYBERSHOKE: снимки и активности
    // -----------------------------------------------------------------------

    /// Записать снимок профиля (payload сохраняется целиком для повторного разбора).
    pub fn record_cs_snapshot(
        &self,
        profile_id: i64,
        fetched_at: DateTime<Utc>,
        source: &str,
        format: &str,
        payload: &str,
        activity_count: usize,
    ) -> AppResult<i64> {
        let hash = crate::models::stable_hash_tagged(
            "cs-snapshot",
            &format!("{profile_id}|{source}|{format}|{payload}"),
        );
        self.conn.execute(
            "INSERT OR IGNORE INTO cybershoke_snapshots
                (profile_id, fetched_at, source, format, payload, payload_hash, activity_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                profile_id,
                fmt_ts(fetched_at),
                source,
                format,
                payload,
                hash,
                activity_count as i64
            ],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM cybershoke_snapshots WHERE payload_hash = ?1",
            params![hash],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    /// Вставить активности с дедупликацией (по ключу активности) в одной транзакции.
    pub fn insert_cs_activities(
        &mut self,
        profile_id: i64,
        snapshot_id: Option<i64>,
        activities: &[CsActivity],
        clock: &GameClock,
    ) -> AppResult<ImportOutcome> {
        let mut outcome = ImportOutcome::default();
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO cs_activities
                    (profile_id, snapshot_id, started_at, ended_at, game_day, mode, map, server,
                     kills, deaths, assists, headshots, damage, weapon_kills, dedupe_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(dedupe_hash) DO NOTHING",
            )?;
            for activity in activities {
                if let Err(err) = activity.validate() {
                    outcome.rejected.push(err.to_string());
                    continue;
                }
                let weapon_json = serde_json::to_string(&activity.weapon_kills)?;
                let game_day = fmt_day(clock.game_day(activity.started_at));
                let changed = stmt.execute(params![
                    profile_id,
                    snapshot_id,
                    fmt_ts(activity.started_at),
                    fmt_ts(activity.ended_at),
                    game_day,
                    activity.mode.as_str(),
                    activity.map,
                    activity.server,
                    activity.kills as i64,
                    activity.deaths as i64,
                    activity.assists as i64,
                    activity.headshots as i64,
                    activity.damage as i64,
                    weapon_json,
                    crate::models::stable_hash_tagged("cs-activity", &activity.dedupe_key())
                ])?;
                if changed > 0 {
                    outcome.inserted += 1;
                } else {
                    outcome.duplicates += 1;
                }
            }
        }
        tx.commit()?;
        Ok(outcome)
    }

    /// Активности за полуинтервал `[from, to)`.
    pub fn cs_activities_between(
        &self,
        profile_id: i64,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> AppResult<Vec<CsActivity>> {
        let sql = format!(
            "SELECT {ACTIVITY_COLUMNS} FROM cs_activities
             WHERE profile_id = ?1 AND started_at >= ?2 AND started_at < ?3
             ORDER BY started_at ASC", ACTIVITY_COLUMNS = ACTIVITY_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![profile_id, fmt_ts(from), fmt_ts(to)], row_to_activity)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Последние активности (для TUI и отчётов).
    pub fn cs_activities_recent(&self, profile_id: i64, limit: usize) -> AppResult<Vec<CsActivity>> {
        let sql = format!(
            "SELECT {ACTIVITY_COLUMNS} FROM cs_activities
             WHERE profile_id = ?1 ORDER BY started_at DESC LIMIT ?2", ACTIVITY_COLUMNS = ACTIVITY_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![profile_id, limit as i64], row_to_activity)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Все активности профиля в хронологическом порядке (для аналитики 30 дней).
    pub fn cs_activities_all(&self, profile_id: i64) -> AppResult<Vec<CsActivity>> {
        let sql = format!(
            "SELECT {ACTIVITY_COLUMNS} FROM cs_activities WHERE profile_id = ?1 ORDER BY started_at ASC", ACTIVITY_COLUMNS = ACTIVITY_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![profile_id], row_to_activity)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    // -----------------------------------------------------------------------
    // FACEIT: матчи
    // -----------------------------------------------------------------------

    /// Вставить матчи FACEIT с дедупликацией по `match_id` в одной транзакции.
    pub fn import_faceit_matches(
        &mut self,
        profile_id: i64,
        matches: &[FaceitMatch],
        clock: &GameClock,
    ) -> AppResult<ImportOutcome> {
        let mut outcome = ImportOutcome::default();
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO faceit_matches
                    (profile_id, match_id, started_at, finished_at, game_day, map, side_start, score,
                     outcome, kills, assists, deaths, damage, rounds, headshots,
                     multi_2k, multi_3k, multi_4k, multi_5k,
                     entry_attempts_t, entry_kills_t, entry_first_deaths_t, entry_trades_t,
                     entry_attempts_ct, entry_kills_ct, entry_first_deaths_ct, entry_trades_ct,
                     elo_before, elo_after, state, source, dedupe_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29,
                         ?30, ?31, ?32)
                 ON CONFLICT(dedupe_hash) DO NOTHING",
            )?;
            for m in matches {
                if let Err(err) = m.validate() {
                    outcome.rejected.push(err.to_string());
                    continue;
                }
                let game_day = fmt_day(clock.game_day(m.started_at));
                let changed = stmt.execute(params![
                    profile_id,
                    m.match_id,
                    fmt_ts(m.started_at),
                    fmt_ts(m.finished_at),
                    game_day,
                    m.map,
                    m.side_start.as_str(),
                    m.score,
                    m.outcome.as_str(),
                    m.kills as i64,
                    m.assists as i64,
                    m.deaths as i64,
                    m.damage as i64,
                    m.rounds as i64,
                    m.headshots as i64,
                    m.multi_2k as i64,
                    m.multi_3k as i64,
                    m.multi_4k as i64,
                    m.multi_5k as i64,
                    m.entry_t.attempts as i64,
                    m.entry_t.kills as i64,
                    m.entry_t.first_deaths as i64,
                    m.entry_t.trades as i64,
                    m.entry_ct.attempts as i64,
                    m.entry_ct.kills as i64,
                    m.entry_ct.first_deaths as i64,
                    m.entry_ct.trades as i64,
                    m.elo_before,
                    m.elo_after,
                    m.state.as_str(),
                    m.source,
                    crate::models::stable_hash_tagged("faceit-match", &m.dedupe_key())
                ])?;
                if changed > 0 {
                    outcome.inserted += 1;
                } else {
                    outcome.duplicates += 1;
                }
            }
        }
        tx.commit()?;
        Ok(outcome)
    }

    /// Матчи за полуинтервал `[from, to)`, по возрастанию времени.
    pub fn faceit_matches_between(
        &self,
        profile_id: i64,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> AppResult<Vec<FaceitMatch>> {
        let sql = format!(
            "SELECT {MATCH_COLUMNS} FROM faceit_matches
             WHERE profile_id = ?1 AND started_at >= ?2 AND started_at < ?3
             ORDER BY started_at ASC", MATCH_COLUMNS = MATCH_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![profile_id, fmt_ts(from), fmt_ts(to)], row_to_match)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Последние `limit` матчей в хронологическом порядке (старые → новые).
    pub fn faceit_matches_recent(&self, profile_id: i64, limit: usize) -> AppResult<Vec<FaceitMatch>> {
        let sql = format!(
            "SELECT {MATCH_COLUMNS} FROM (
                 SELECT {MATCH_COLUMNS} FROM faceit_matches
                 WHERE profile_id = ?1 ORDER BY started_at DESC LIMIT ?2
             ) ORDER BY started_at ASC", MATCH_COLUMNS = MATCH_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![profile_id, limit as i64], row_to_match)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Все матчи профиля (хронологически) — для окон 7/30 дней и челленджа.
    pub fn faceit_matches_all(&self, profile_id: i64) -> AppResult<Vec<FaceitMatch>> {
        let sql =
            format!("SELECT {MATCH_COLUMNS} FROM faceit_matches WHERE profile_id = ?1 ORDER BY started_at ASC", MATCH_COLUMNS = MATCH_COLUMNS);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![profile_id], row_to_match)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Обновить тег состояния матча (`focused`/`autopilot`/`tired`/`tilted`).
    pub fn update_match_state(
        &self,
        profile_id: i64,
        match_id: &str,
        state: MatchState,
    ) -> AppResult<usize> {
        let changed = self.conn.execute(
            "UPDATE faceit_matches SET state = ?1 WHERE profile_id = ?2 AND match_id = ?3",
            params![state.as_str(), profile_id, match_id],
        )?;
        if changed == 0 {
            return Err(AppError::not_found(format!(
                "матч `{match_id}` не найден у активного профиля FACEIT"
            )));
        }
        Ok(changed)
    }

    // -----------------------------------------------------------------------
    // Разминка
    // -----------------------------------------------------------------------

    /// Записать/заменить запись о разминке за игровой день.
    pub fn upsert_warmup(&self, warmup: &WarmupSample, profile_id: i64) -> AppResult<()> {
        self.conn.execute(
            "INSERT INTO warmups (profile_id, game_day, kills, source, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(profile_id, game_day, source) DO UPDATE SET
                kills = excluded.kills,
                note = excluded.note,
                created_at = excluded.created_at",
            params![
                profile_id,
                fmt_day(warmup.game_day),
                warmup.kills as i64,
                warmup.source.as_str(),
                warmup.note,
                fmt_ts(warmup.created_at)
            ],
        )?;
        Ok(())
    }

    /// Разминки за диапазон игровых дней (включительно).
    pub fn warmups_between(
        &self,
        profile_id: i64,
        from_day: NaiveDate,
        to_day: NaiveDate,
    ) -> AppResult<Vec<WarmupSample>> {
        let mut stmt = self.conn.prepare(
            "SELECT game_day, kills, source, note, created_at FROM warmups
             WHERE profile_id = ?1 AND game_day >= ?2 AND game_day <= ?3 ORDER BY game_day",
        )?;
        let rows = stmt.query_map(
            params![profile_id, fmt_day(from_day), fmt_day(to_day)],
            |row| {
                let day_raw: String = row.get(0)?;
                let game_day = date_from_text(day_raw, 0)?;
                let source_raw: String = row.get(2)?;
                let source = WarmupSource::parse(&source_raw).unwrap_or(WarmupSource::Manual);
                let created_raw: String = row.get(4)?;
                Ok(WarmupSample {
                    game_day,
                    kills: i64_to_u32(row.get(1)?),
                    source,
                    note: row.get(3)?,
                    created_at: ts_from_text(created_raw, 4)?,
                })
            },
        )?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    // -----------------------------------------------------------------------
    // Сон
    // -----------------------------------------------------------------------

    pub fn add_sleep(&self, sleep: &SleepLog) -> AppResult<i64> {
        sleep.validate()?;
        self.conn.execute(
            "INSERT INTO sleep_logs (game_day, bed_at, wake_at, duration_minutes, wellbeing, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                fmt_day(sleep.game_day),
                fmt_ts(sleep.bed_at),
                fmt_ts(sleep.wake_at),
                sleep.duration_minutes,
                sleep.wellbeing as i64,
                sleep.note,
                fmt_ts(Utc::now())
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn sleep_between(&self, from_day: NaiveDate, to_day: NaiveDate) -> AppResult<Vec<SleepLog>> {
        let sql = format!(
            "SELECT {SLEEP_COLUMNS} FROM sleep_logs WHERE game_day >= ?1 AND game_day <= ?2 ORDER BY game_day", SLEEP_COLUMNS = SLEEP_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![fmt_day(from_day), fmt_day(to_day)], row_to_sleep)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    pub fn latest_sleep(&self) -> AppResult<Option<SleepLog>> {
        let sql = format!("SELECT {SLEEP_COLUMNS} FROM sleep_logs ORDER BY wake_at DESC LIMIT 1", SLEEP_COLUMNS = SLEEP_COLUMNS);
        let mut stmt = self.conn.prepare(&sql)?;
        Ok(stmt.query_row([], row_to_sleep).optional()?)
    }

    // -----------------------------------------------------------------------
    // Сенса
    // -----------------------------------------------------------------------

    /// Зафиксировать DPI/sens/eDPI за игровой день (перезапись за тот же день).
    pub fn upsert_sens(&self, entry: &SensEntry) -> AppResult<()> {
        self.conn.execute(
            "INSERT INTO sens_log (game_day, dpi, sens, edpi, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(game_day) DO UPDATE SET
                dpi = excluded.dpi,
                sens = excluded.sens,
                edpi = excluded.edpi,
                note = excluded.note,
                created_at = excluded.created_at",
            params![
                fmt_day(entry.game_day),
                entry.dpi as i64,
                entry.sens,
                entry.edpi,
                entry.note,
                fmt_ts(entry.created_at)
            ],
        )?;
        Ok(())
    }

    pub fn sens_between(&self, from_day: NaiveDate, to_day: NaiveDate) -> AppResult<Vec<SensEntry>> {
        let sql = format!(
            "SELECT {SENS_COLUMNS} FROM sens_log WHERE game_day >= ?1 AND game_day <= ?2 ORDER BY game_day", SENS_COLUMNS = SENS_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![fmt_day(from_day), fmt_day(to_day)], row_to_sens)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    pub fn latest_sens(&self) -> AppResult<Option<SensEntry>> {
        let sql = format!("SELECT {SENS_COLUMNS} FROM sens_log ORDER BY game_day DESC LIMIT 1", SENS_COLUMNS = SENS_COLUMNS);
        let mut stmt = self.conn.prepare(&sql)?;
        Ok(stmt.query_row([], row_to_sens).optional()?)
    }

    // -----------------------------------------------------------------------
    // Ошибки (база ошибок)
    // -----------------------------------------------------------------------

    pub fn add_mistake(&self, mistake: &Mistake) -> AppResult<i64> {
        self.conn.execute(
            "INSERT INTO mistakes (game_day, created_at, category, map, round_no, tick, match_ref, note, fixed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                fmt_day(mistake.game_day),
                fmt_ts(mistake.created_at),
                mistake.category.as_str(),
                mistake.map,
                mistake.round_no.map(|r| r as i64),
                mistake.tick,
                mistake.match_ref,
                mistake.note,
                if mistake.fixed { 1i64 } else { 0i64 }
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn mark_mistake_fixed(&self, id: i64) -> AppResult<()> {
        let changed = self
            .conn
            .execute("UPDATE mistakes SET fixed = 1 WHERE id = ?1", params![id])?;
        if changed == 0 {
            return Err(AppError::not_found(format!("ошибка с id={id} не найдена")));
        }
        Ok(())
    }

    pub fn mistakes_since(&self, from_day: NaiveDate) -> AppResult<Vec<Mistake>> {
        let sql = format!(
            "SELECT {MISTAKE_COLUMNS} FROM mistakes WHERE game_day >= ?1 ORDER BY created_at DESC", MISTAKE_COLUMNS = MISTAKE_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![fmt_day(from_day)], row_to_mistake)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Топ категорий ошибок за период: (категория, всего, исправлено).
    pub fn mistake_counts_since(
        &self,
        from_day: NaiveDate,
    ) -> AppResult<Vec<(MistakeCategory, usize, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT category, COUNT(*), SUM(fixed) FROM mistakes
             WHERE game_day >= ?1 GROUP BY category",
        )?;
        let rows = stmt.query_map(params![fmt_day(from_day)], |row| {
            let cat_raw: String = row.get(0)?;
            let total: i64 = row.get(1)?;
            let fixed: i64 = row.get::<_, Option<i64>>(2)?.unwrap_or(0);
            let category = MistakeCategory::parse(&cat_raw).unwrap_or(MistakeCategory::EarlyFire);
            Ok((category, total.max(0) as usize, fixed.max(0) as usize))
        })?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        result.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(result)
    }

    // -----------------------------------------------------------------------
    // Демо
    // -----------------------------------------------------------------------

    /// Импорт демо-файла: дедупликация по хэшу содержимого, события в транзакции.
    pub fn import_demo_file(
        &mut self,
        file: &DemoFile,
        raw_path: &str,
        demo_hash: &str,
    ) -> AppResult<(i64, usize, bool)> {
        if let Some(existing) = self.demo_id_by_hash(demo_hash)? {
            return Ok((existing, 0, true));
        }
        let rounds_json = serde_json::to_string(&file.rounds)?;
        let tx = self.conn.transaction()?;
        let demo_id = {
            tx.execute(
                "INSERT INTO demo_files (match_ref, map, player, tick_rate, demo_hash, imported_at, event_count, raw_path, rounds_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    file.match_ref,
                    file.map,
                    file.player,
                    file.tick_rate.unwrap_or(64) as i64,
                    demo_hash,
                    fmt_ts(Utc::now()),
                    file.events.len() as i64,
                    raw_path,
                    rounds_json
                ],
            )?;
            tx.last_insert_rowid()
        };
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO demo_events
                    (demo_id, round, tick, event_type, attacker, victim, weapon, damage,
                     pos_x, pos_y, pos_z, traded, seconds_into_round)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            for event in &file.events {
                let (px, py, pz) = match event.position {
                    Some(pos) => (Some(pos[0]), Some(pos[1]), Some(pos[2])),
                    None => (None, None, None),
                };
                stmt.execute(params![
                    demo_id,
                    event.round as i64,
                    event.tick,
                    event.event_type.as_str(),
                    event.attacker,
                    event.victim,
                    event.weapon,
                    event.damage.map(|d| d as i64),
                    px,
                    py,
                    pz,
                    if event.traded { 1i64 } else { 0i64 },
                    event.seconds_into_round
                ])?;
                inserted += 1;
            }
        }
        tx.commit()?;
        Ok((demo_id, inserted, false))
    }

    fn demo_id_by_hash(&self, demo_hash: &str) -> AppResult<Option<i64>> {
        let id = self
            .conn
            .query_row(
                "SELECT id FROM demo_files WHERE demo_hash = ?1",
                params![demo_hash],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id)
    }

    /// Список импортированных демо: (id, match_ref, map, event_count, imported_at).
    pub fn demo_files(&self) -> AppResult<Vec<(i64, String, String, usize, DateTime<Utc>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, match_ref, map, event_count, imported_at FROM demo_files ORDER BY imported_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let imported_raw: String = row.get(4)?;
            let count: i64 = row.get(3)?;
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                count.max(0) as usize,
                ts_from_text(imported_raw, 4)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Восстановить демо-файл из БД (для генерации `demo_gototick`).
    pub fn load_demo_file(&self, demo_id: i64) -> AppResult<DemoFile> {
        let (match_ref, map, player, tick_rate, rounds_json) = self
            .conn
            .query_row(
                "SELECT match_ref, map, player, tick_rate, rounds_json FROM demo_files WHERE id = ?1",
                params![demo_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| AppError::not_found(format!("демо с id={demo_id} не найден")))?;
        let rounds: Vec<DemoRoundInfo> = serde_json::from_str(&rounds_json).unwrap_or_default();
        let mut stmt = self.conn.prepare(
            "SELECT round, tick, event_type, attacker, victim, weapon, damage, pos_x, pos_y, pos_z, traded, seconds_into_round
             FROM demo_events WHERE demo_id = ?1 ORDER BY round, tick",
        )?;
        let rows = stmt.query_map(params![demo_id], |row| {
            let event_raw: String = row.get(2)?;
            let px: Option<f64> = row.get(7)?;
            let py: Option<f64> = row.get(8)?;
            let pz: Option<f64> = row.get(9)?;
            let position = match (px, py, pz) {
                (Some(x), Some(y), Some(z)) => Some([x, y, z]),
                _ => None,
            };
            let damage: Option<i64> = row.get(6)?;
            Ok(DemoEvent {
                round: i64_to_u32(row.get::<_, i64>(0)?),
                tick: row.get(1)?,
                event_type: DemoEventType::parse(&event_raw),
                attacker: row.get(3)?,
                victim: row.get(4)?,
                weapon: row.get(5)?,
                damage: damage.map(|d| d.max(0).min(u32::MAX as i64) as u32),
                position,
                traded: row.get::<_, i64>(10)? != 0,
                seconds_into_round: row.get(11)?,
            })
        })?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(DemoFile {
            match_ref,
            map,
            player,
            tick_rate: Some(i64_to_u32(tick_rate).max(1)),
            events,
            rounds,
        })
    }

    // -----------------------------------------------------------------------
    // Челлендж
    // -----------------------------------------------------------------------

    /// Создать челлендж (если он ещё не создан) и вернуть текущий.
    pub fn ensure_challenge(&self, started_on: NaiveDate, days: u32, target_kills: u32) -> AppResult<Challenge> {
        let existing: Option<(String, i64, i64)> = self
            .conn
            .query_row(
                "SELECT started_on, days, target_kills FROM challenge WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((started_raw, days, target)) = existing {
            return Ok(Challenge {
                started_on: parse_day(&started_raw)?,
                days: i64_to_u32(days),
                target_kills: i64_to_u32(target),
            });
        }
        self.conn.execute(
            "INSERT INTO challenge (id, started_on, days, target_kills) VALUES (1, ?1, ?2, ?3)",
            params![fmt_day(started_on), days as i64, target_kills as i64],
        )?;
        Ok(Challenge {
            started_on,
            days,
            target_kills,
        })
    }

    /// Сбросить и пересоздать челлендж с новой датой старта.
    ///
    /// Перед удалением строки челленджа создаётся резервная копия БД:
    /// так историю цикла можно восстановить, если дата старта задана ошибочно.
    pub fn restart_challenge(
        &self,
        started_on: NaiveDate,
        days: u32,
        target_kills: u32,
    ) -> AppResult<Challenge> {
        if self.path.to_string_lossy() != ":memory:" {
            self.backup("before-challenge-restart")?;
        }
        self.conn.execute("DELETE FROM challenge", [])?;
        self.ensure_challenge(started_on, days, target_kills)
    }

    pub fn challenge(&self) -> AppResult<Option<Challenge>> {
        let existing: Option<(String, i64, i64)> = self
            .conn
            .query_row(
                "SELECT started_on, days, target_kills FROM challenge WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        match existing {
            Some((started_raw, days, target)) => Ok(Some(Challenge {
                started_on: parse_day(&started_raw)?,
                days: i64_to_u32(days),
                target_kills: i64_to_u32(target),
            })),
            None => Ok(None),
        }
    }

    // -----------------------------------------------------------------------
    // Бэкапы и статистика
    // -----------------------------------------------------------------------

    /// Создать резервную копию файла БД в `./data/backups/`.
    pub fn backup(&self, reason: &str) -> AppResult<PathBuf> {
        if self.path.to_string_lossy() == ":memory:" {
            return Err(AppError::config(
                "БД в памяти нельзя сохранить в файл — используйте файловую БД",
            ));
        }
        std::fs::create_dir_all(&self.backups_dir).map_err(|e| {
            AppError::io(
                format!("создание каталога бэкапов {}", self.backups_dir.display()),
                e,
            )
        })?;
        // Слить WAL в основной файл, чтобы копия была целостной.
        let _ = self
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let stamp = Utc::now().format("%Y%m%d-%H%M%S");
        let safe_reason: String = reason
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect();
        let file_name = format!(
            "{}-{}-{}.sqlite3",
            self.path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("cs_grind_os"),
            stamp,
            safe_reason
        );
        let target = self.backups_dir.join(file_name);
        std::fs::copy(&self.path, &target).map_err(|e| {
            AppError::io(
                format!(
                    "копирование {} → {}",
                    self.path.display(),
                    target.display()
                ),
                e,
            )
        })?;
        self.conn.execute(
            "INSERT INTO backup_log (created_at, path, reason) VALUES (?1, ?2, ?3)",
            params![fmt_ts(Utc::now()), target.to_string_lossy(), reason],
        )?;
        Ok(target)
    }

    /// Последние бэкапы: (время, путь, причина).
    pub fn backups(&self) -> AppResult<Vec<(DateTime<Utc>, String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT created_at, path, reason FROM backup_log ORDER BY id DESC LIMIT 50")?;
        let rows = stmt.query_map([], |row| {
            let created_raw: String = row.get(0)?;
            Ok((
                ts_from_text(created_raw, 0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Счётчики содержимого.
    pub fn stats(&self) -> AppResult<DbStats> {
        let count = |table: &str| -> AppResult<i64> {
            let sql = format!("SELECT COUNT(*) FROM {table}");
            let value: i64 = self.conn.query_row(&sql, [], |row| row.get(0))?;
            Ok(value)
        };
        Ok(DbStats {
            profiles: count("profiles")?,
            cs_snapshots: count("cybershoke_snapshots")?,
            cs_activities: count("cs_activities")?,
            faceit_matches: count("faceit_matches")?,
            warmups: count("warmups")?,
            mistakes: count("mistakes")?,
            demos: count("demo_files")?,
            sleep_logs: count("sleep_logs")?,
            sens_entries: count("sens_log")?,
        })
    }
}

// ---------------------------------------------------------------------------
// Преобразования строк SQLite → модели
// ---------------------------------------------------------------------------

fn conv_err(index: usize, err: AppError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(err))
}

/// Счётчик из БД: отрицательные значения приводим к нулю, сверху ограничиваем u32.
fn i64_to_u32(value: i64) -> u32 {
    if value <= 0 {
        0
    } else {
        value.min(u32::MAX as i64) as u32
    }
}

fn ts_from_text(raw: String, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    parse_timestamp(&raw).map_err(|err| conv_err(index, err))
}

fn date_from_text(raw: String, index: usize) -> rusqlite::Result<NaiveDate> {
    parse_day(&raw).map_err(|err| conv_err(index, err))
}

fn row_to_profile(row: &Row<'_>) -> rusqlite::Result<Profile> {
    let platform_raw: String = row.get(1)?;
    let platform = Platform::parse(&platform_raw).map_err(|err| conv_err(1, err))?;
    let created_raw: String = row.get(6)?;
    Ok(Profile {
        id: row.get(0)?,
        platform,
        handle: row.get(2)?,
        url: row.get(3)?,
        steam_id: row.get(4)?,
        display_name: row.get(5)?,
        created_at: ts_from_text(created_raw, 6)?,
        is_active: row.get::<_, i64>(7)? != 0,
    })
}

fn row_to_activity(row: &Row<'_>) -> rusqlite::Result<CsActivity> {
    let started_raw: String = row.get(2)?;
    let ended_raw: String = row.get(3)?;
    let mode_raw: String = row.get(5)?;
    let weapons_raw: String = row.get(13)?;
    let weapon_kills: BTreeMap<String, u32> =
        serde_json::from_str(&weapons_raw).unwrap_or_default();
    Ok(CsActivity {
        started_at: ts_from_text(started_raw, 2)?,
        ended_at: ts_from_text(ended_raw, 3)?,
        mode: CsMode::parse(&mode_raw),
        map: row.get(6)?,
        server: row.get(7)?,
        kills: i64_to_u32(row.get(8)?),
        deaths: i64_to_u32(row.get(9)?),
        assists: i64_to_u32(row.get(10)?),
        headshots: i64_to_u32(row.get(11)?),
        damage: i64_to_u32(row.get(12)?),
        weapon_kills,
    })
}

fn row_to_match(row: &Row<'_>) -> rusqlite::Result<FaceitMatch> {
    let started_raw: String = row.get(3)?;
    let finished_raw: String = row.get(4)?;
    let side_raw: String = row.get(7)?;
    let outcome_raw: String = row.get(9)?;
    let state_raw: String = row.get(30)?;
    let side_start = Side::parse(&side_raw).unwrap_or(Side::T);
    let state = MatchState::parse(&state_raw).unwrap_or(MatchState::Focused);
    Ok(FaceitMatch {
        match_id: row.get(2)?,
        started_at: ts_from_text(started_raw, 3)?,
        finished_at: ts_from_text(finished_raw, 4)?,
        map: row.get(6)?,
        side_start,
        score: row.get(8)?,
        outcome: MatchOutcome::parse(&outcome_raw),
        kills: i64_to_u32(row.get(10)?),
        assists: i64_to_u32(row.get(11)?),
        deaths: i64_to_u32(row.get(12)?),
        damage: i64_to_u32(row.get(13)?),
        rounds: i64_to_u32(row.get(14)?),
        headshots: i64_to_u32(row.get(15)?),
        multi_2k: i64_to_u32(row.get(16)?),
        multi_3k: i64_to_u32(row.get(17)?),
        multi_4k: i64_to_u32(row.get(18)?),
        multi_5k: i64_to_u32(row.get(19)?),
        entry_t: EntryStats::new(
            i64_to_u32(row.get(20)?),
            i64_to_u32(row.get(21)?),
            i64_to_u32(row.get(22)?),
            i64_to_u32(row.get(23)?),
        ),
        entry_ct: EntryStats::new(
            i64_to_u32(row.get(24)?),
            i64_to_u32(row.get(25)?),
            i64_to_u32(row.get(26)?),
            i64_to_u32(row.get(27)?),
        ),
        elo_before: row.get::<_, Option<i64>>(28)?.map(|v| v as i32),
        elo_after: row.get::<_, Option<i64>>(29)?.map(|v| v as i32),
        state,
        source: row.get(31)?,
    })
}

fn row_to_mistake(row: &Row<'_>) -> rusqlite::Result<Mistake> {
    let day_raw: String = row.get(1)?;
    let created_raw: String = row.get(2)?;
    let category_raw: String = row.get(3)?;
    let category =
        MistakeCategory::parse(&category_raw).map_err(|err| conv_err(3, err))?;
    Ok(Mistake {
        id: row.get(0)?,
        game_day: date_from_text(day_raw, 1)?,
        created_at: ts_from_text(created_raw, 2)?,
        category,
        map: row.get(4)?,
        round_no: row.get::<_, Option<i64>>(5)?.map(|v| i64_to_u32(v)),
        tick: row.get(6)?,
        match_ref: row.get(7)?,
        note: row.get(8)?,
        fixed: row.get::<_, i64>(9)? != 0,
    })
}

fn row_to_sleep(row: &Row<'_>) -> rusqlite::Result<SleepLog> {
    let day_raw: String = row.get(1)?;
    let bed_raw: String = row.get(2)?;
    let wake_raw: String = row.get(3)?;
    Ok(SleepLog {
        id: row.get(0)?,
        game_day: date_from_text(day_raw, 1)?,
        bed_at: ts_from_text(bed_raw, 2)?,
        wake_at: ts_from_text(wake_raw, 3)?,
        duration_minutes: row.get(4)?,
        wellbeing: i64_to_u32(row.get(5)?).min(5).max(1) as u8,
        note: row.get(6)?,
    })
}

fn row_to_sens(row: &Row<'_>) -> rusqlite::Result<SensEntry> {
    let day_raw: String = row.get(1)?;
    let created_raw: String = row.get(6)?;
    Ok(SensEntry {
        id: row.get(0)?,
        game_day: date_from_text(day_raw, 1)?,
        dpi: i64_to_u32(row.get(2)?),
        sens: row.get(3)?,
        edpi: row.get(4)?,
        note: row.get(5)?,
        created_at: ts_from_text(created_raw, 6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{stable_hash_tagged, CsActivity, EntryStats, Side};
    use chrono::Duration;

    fn sample_activity(start: &str, minutes: i64, kills: u32) -> CsActivity {
        let started_at = parse_timestamp(start).expect("время");
        CsActivity {
            started_at,
            ended_at: started_at + Duration::minutes(minutes),
            mode: CsMode::DmPro,
            map: "de_mirage".to_string(),
            server: "eu-1".to_string(),
            kills,
            deaths: kills / 2,
            assists: 1,
            headshots: kills / 2,
            damage: kills * 100,
            weapon_kills: BTreeMap::new(),
        }
    }

    fn sample_match(id: &str, start: &str, minutes: i64) -> FaceitMatch {
        let started_at = parse_timestamp(start).expect("время");
        FaceitMatch {
            match_id: id.to_string(),
            started_at,
            finished_at: started_at + Duration::minutes(minutes),
            map: "Mirage".to_string(),
            side_start: Side::T,
            score: "13:9".to_string(),
            outcome: MatchOutcome::Win,
            kills: 20,
            assists: 5,
            deaths: 15,
            damage: 2400,
            rounds: 22,
            headshots: 10,
            multi_2k: 3,
            multi_3k: 1,
            multi_4k: 0,
            multi_5k: 0,
            entry_t: EntryStats::new(5, 3, 2, 1),
            entry_ct: EntryStats::new(4, 2, 2, 1),
            elo_before: Some(2000),
            elo_after: Some(2025),
            state: MatchState::Focused,
            source: "import".to_string(),
        }
    }

    fn temp_db(name: &str) -> (Db, PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "cs_grind_os_test_{}_{}_{}.sqlite3",
            name,
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let db = Db::open_path(&path).expect("открыть тестовую БД");
        (db, path)
    }

    fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
    }

    #[test]
    fn schema_version_is_current_after_open() {
        let (db, path) = temp_db("schema");
        assert_eq!(db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        assert_eq!(db.stats().unwrap().profiles, 0);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn config_roundtrip_through_db() {
        let (db, path) = temp_db("config");
        assert_eq!(db.load_config().unwrap().timezone_name, "Asia/Yekaterinburg");
        let cfg = db.set_config_value("day_boundary_hour", "6").unwrap();
        assert_eq!(cfg.day_boundary_hour, 6);
        assert_eq!(
            db.get_config_value("utc_offset_minutes").unwrap().unwrap(),
            "300"
        );
        assert!(db.set_config_value("unknown", "1").is_err());
        let clock = db.clock().unwrap();
        assert_eq!(clock.boundary_hour, 6);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn profiles_activate_and_switch() {
        let (db, path) = temp_db("profiles");
        let first = db
            .upsert_profile(Platform::Faceit, "alpha", "https://faceit/alpha", None, Some("Alpha"))
            .unwrap();
        let active = db.active_profile(Platform::Faceit).unwrap().unwrap();
        assert_eq!(active.id, first);
        let second = db
            .upsert_profile(Platform::Faceit, "beta", "", None, None)
            .unwrap();
        db.activate_profile_by_handle(Platform::Faceit, "beta").unwrap();
        assert_eq!(db.active_profile(Platform::Faceit).unwrap().unwrap().id, second);
        // Повторный upsert того же ника не создаёт дубликат.
        let again = db
            .upsert_profile(Platform::Faceit, "alpha", "", None, None)
            .unwrap();
        assert_eq!(first, again);
        assert_eq!(db.list_profiles(Some(Platform::Faceit)).unwrap().len(), 2);
        assert!(db.activate_profile_by_handle(Platform::Faceit, "gamma").is_err());
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn cs_activities_are_deduplicated() {
        let (mut db, path) = temp_db("cs_dedupe");
        let clock = GameClock::new(300, 4).unwrap();
        let profile_id = db
            .upsert_profile(Platform::Cybershoke, "player", "", Some("76561198000000000"), None)
            .unwrap();
        let activities = vec![
            sample_activity("2026-01-05T10:00:00Z", 20, 60),
            sample_activity("2026-01-05T10:25:00Z", 20, 55),
        ];
        let snapshot = db
            .record_cs_snapshot(profile_id, Utc::now(), "file", "json", "{}", 2)
            .unwrap();
        let first = db
            .insert_cs_activities(profile_id, Some(snapshot), &activities, &clock)
            .unwrap();
        assert_eq!(first.inserted, 2);
        let second = db
            .insert_cs_activities(profile_id, Some(snapshot), &activities, &clock)
            .unwrap();
        assert_eq!(second.inserted, 0);
        assert_eq!(second.duplicates, 2);
        assert_eq!(db.cs_activities_all(profile_id).unwrap().len(), 2);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn faceit_matches_deduplicate_by_match_id() {
        let (mut db, path) = temp_db("faceit_dedupe");
        let clock = GameClock::new(300, 4).unwrap();
        let profile_id = db
            .upsert_profile(Platform::Faceit, "nick", "", None, None)
            .unwrap();
        let matches = vec![
            sample_match("1-aaa", "2026-01-05T12:00:00Z", 45),
            sample_match("1-bbb", "2026-01-05T13:00:00Z", 50),
            // дубликат по match_id, но с другим временем
            sample_match("1-aaa", "2026-01-05T12:05:00Z", 45),
        ];
        let outcome = db
            .import_faceit_matches(profile_id, &matches, &clock)
            .unwrap();
        assert_eq!(outcome.inserted, 2);
        assert_eq!(outcome.duplicates, 1);
        assert_eq!(db.faceit_matches_all(profile_id).unwrap().len(), 2);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn invalid_matches_are_rejected_not_panicking() {
        let (mut db, path) = temp_db("faceit_reject");
        let clock = GameClock::new(300, 4).unwrap();
        let profile_id = db.upsert_profile(Platform::Faceit, "nick", "", None, None).unwrap();
        let mut broken = sample_match("1-broken", "2026-01-05T12:00:00Z", 45);
        broken.finished_at = broken.started_at + Duration::seconds(5);
        let outcome = db
            .import_faceit_matches(profile_id, &[broken], &clock)
            .unwrap();
        assert_eq!(outcome.inserted, 0);
        assert_eq!(outcome.rejected.len(), 1);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn warmup_upsert_replaces_same_day_source() {
        let (db, path) = temp_db("warmup");
        let profile_id = db.upsert_profile(Platform::Cybershoke, "p", "", None, None).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let first = WarmupSample {
            game_day: day,
            kills: 120,
            source: WarmupSource::Manual,
            note: "ручная корректировка".to_string(),
            created_at: Utc::now(),
        };
        db.upsert_warmup(&first, profile_id).unwrap();
        let second = WarmupSample {
            kills: 260,
            ..first
        };
        db.upsert_warmup(&second, profile_id).unwrap();
        let rows = db.warmups_between(profile_id, day, day).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kills, 260);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn mistakes_counts_and_fix() {
        let (db, path) = temp_db("mistakes");
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        for (idx, cat) in [
            MistakeCategory::DryPeek,
            MistakeCategory::DryPeek,
            MistakeCategory::SprayHigh,
        ]
        .iter()
        .enumerate()
        {
            let mistake = Mistake {
                id: 0,
                game_day: day,
                created_at: Utc::now() + Duration::seconds(idx as i64),
                category: *cat,
                map: "Mirage".to_string(),
                round_no: Some(3),
                tick: Some(1000 + idx as i64),
                match_ref: "1-aaa".to_string(),
                note: String::new(),
                fixed: false,
            };
            db.add_mistake(&mistake).unwrap();
        }
        let counts = db.mistake_counts_since(day).unwrap();
        assert_eq!(counts[0].0, MistakeCategory::DryPeek);
        assert_eq!(counts[0].1, 2);
        db.mark_mistake_fixed(1).unwrap();
        let counts = db.mistake_counts_since(day).unwrap();
        let dry = counts
            .iter()
            .find(|(c, _, _)| *c == MistakeCategory::DryPeek)
            .expect("категория есть");
        assert_eq!(dry.2, 1);
        assert!(db.mark_mistake_fixed(999).is_err());
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn demo_import_is_deduplicated_by_hash() {
        let (mut db, path) = temp_db("demo");
        let demo = DemoFile {
            match_ref: "1-aaa".to_string(),
            map: "Mirage".to_string(),
            player: Some("nick".to_string()),
            tick_rate: Some(64),
            events: vec![DemoEvent {
                round: 1,
                tick: 640,
                event_type: DemoEventType::Kill,
                attacker: Some("nick".to_string()),
                victim: Some("enemy".to_string()),
                weapon: Some("ak47".to_string()),
                damage: Some(100),
                position: Some([1.0, 2.0, 3.0]),
                traded: false,
                seconds_into_round: Some(10.0),
            }],
            rounds: vec![DemoRoundInfo {
                round: 1,
                winner: Some(Side::T),
                reason: None,
            }],
        };
        let hash = stable_hash_tagged("demo", "1-aaa|1");
        let (id1, inserted, dup1) = db.import_demo_file(&demo, "samples/demo.json", &hash).unwrap();
        assert_eq!((inserted, dup1), (1, false));
        let (id2, inserted2, dup2) = db.import_demo_file(&demo, "samples/demo.json", &hash).unwrap();
        assert_eq!((inserted2, dup2), (0, true));
        assert_eq!(id1, id2);
        let loaded = db.load_demo_file(id1).unwrap();
        assert_eq!(loaded.events.len(), 1);
        assert_eq!(loaded.events[0].position, Some([1.0, 2.0, 3.0]));
        assert_eq!(loaded.rounds.len(), 1);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn challenge_is_created_once() {
        let (db, path) = temp_db("challenge");
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let first = db.ensure_challenge(start, 30, 7500).unwrap();
        let second = db.ensure_challenge(NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(), 30, 7500).unwrap();
        assert_eq!(first.started_on, second.started_on);
        assert_eq!(second.days, 30);
        let restarted = db
            .restart_challenge(NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(), 30, 7500)
            .unwrap();
        assert_eq!(
            restarted.started_on,
            NaiveDate::from_ymd_opt(2026, 2, 1).unwrap()
        );
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn backup_creates_file() {
        let (db, path) = temp_db("backup");
        let target = db.backup("test").unwrap();
        assert!(target.exists());
        let _ = std::fs::remove_file(&target);
        assert_eq!(db.backups().unwrap().len(), 1);
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn sleep_and_sens_roundtrip() {
        let (db, path) = temp_db("sleep");
        let wake = parse_timestamp("2026-01-05T06:30:00Z").unwrap();
        let sleep = SleepLog {
            id: 0,
            game_day: NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
            bed_at: wake - Duration::hours(8),
            wake_at: wake,
            duration_minutes: 480,
            wellbeing: 4,
            note: "норм".to_string(),
        };
        db.add_sleep(&sleep).unwrap();
        let latest = db.latest_sleep().unwrap().unwrap();
        assert_eq!(latest.duration_minutes, 480);

        let entry = SensEntry::new(
            NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
            800,
            1.05,
            "базовая".to_string(),
            Utc::now(),
        )
        .unwrap();
        db.upsert_sens(&entry).unwrap();
        let latest = db.latest_sens().unwrap().unwrap();
        assert!((latest.edpi - 840.0).abs() < 0.001);
        drop(db);
        cleanup(&path);
    }
}
