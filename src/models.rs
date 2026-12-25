//! Доменные модели `cs_grind_os`.
//!
//! Здесь нет ввода-вывода: только структуры данных, перечисления, валидация
//! пользовательских значений, часовой пояс / граница игрового дня и конфиг.
//! Вся математика показателей живёт в `metrics.rs`, доступ к данным — в `db.rs`.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{
    DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Timelike, Utc, Weekday,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AppError, AppResult};

// ---------------------------------------------------------------------------
// Целевые константы 30-дневного цикла
// ---------------------------------------------------------------------------

/// Дневная цель DM-киллов.
pub const DAILY_DM_TARGET: u32 = 250;
/// Длительность челленджа в днях.
pub const CHALLENGE_DAYS: u32 = 30;
/// Цель челленджа: 250 * 30.
pub const CHALLENGE_TARGET_KILLS: u32 = 7_500;
/// Минимум соревновательных матчей в день.
pub const DAILY_MATCH_MIN: u32 = 3;
/// Мягкий предел матчей в день (6-я катка — предупреждение).
pub const DAILY_MATCH_MAX: u32 = 5;
/// Порог «полной разминки»: 150+ DM-киллов до первого матча FACEIT.
pub const FULL_WARMUP_KILLS: u32 = 150;
/// Часовой пояс по умолчанию.
pub const DEFAULT_TIMEZONE: &str = "Asia/Yekaterinburg";
/// Смещение по умолчанию (UTC+5).
pub const DEFAULT_UTC_OFFSET_MINUTES: i32 = 300;
/// Граница игрового дня по умолчанию (04:00 локального времени).
pub const DEFAULT_DAY_BOUNDARY_HOUR: u32 = 4;
/// Порог простоя для нарезки сессий CYBERSHOKE (минуты).
pub const DEFAULT_IDLE_THRESHOLD_MINUTES: u32 = 30;
/// Напоминание о паузе для глаз/кисти (минуты игры).
pub const DEFAULT_SESSION_REMINDER_MINUTES: u32 = 180;
/// Минимальная правдоподобная длительность матча FACEIT (секунды).
pub const MIN_MATCH_SECONDS: i64 = 600;
/// Максимальная правдоподобная длительность матча FACEIT (секунды, 3 часа).
pub const MAX_MATCH_SECONDS: i64 = 10_800;
/// Пауза между HTTP-запросами по умолчанию (мс).
pub const DEFAULT_RATE_LIMIT_MS: u64 = 1_500;
/// Таймаут HTTP-запроса по умолчанию (секунды).
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 20;
/// Количество ретраев HTTP по умолчанию.
pub const DEFAULT_HTTP_RETRIES: u32 = 3;

// ---------------------------------------------------------------------------
// Платформа и профили
// ---------------------------------------------------------------------------

/// Платформа, с которой берутся данные.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Cybershoke,
    Faceit,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Cybershoke => "cybershoke",
            Platform::Faceit => "faceit",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Platform::Cybershoke => "CYBERSHOKE",
            Platform::Faceit => "FACEIT",
        }
    }

    pub fn parse(raw: &str) -> AppResult<Self> {
        let norm = normalize_token(raw);
        match norm.as_str() {
            "cybershoke" | "cs" | "cyber" => Ok(Platform::Cybershoke),
            "faceit" | "fce" | "faceitcom" => Ok(Platform::Faceit),
            other => Err(AppError::validation(format!(
                "неизвестная платформа `{other}` (ожидается cybershoke или faceit)"
            ))),
        }
    }

    pub fn kind(&self) -> crate::error::SourceKind {
        match self {
            Platform::Cybershoke => crate::error::SourceKind::Cybershoke,
            Platform::Faceit => crate::error::SourceKind::Faceit,
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Привязанный профиль игрока (CYBERSHOKE или FACEIT).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: i64,
    pub platform: Platform,
    pub handle: String,
    pub url: String,
    pub steam_id: Option<String>,
    pub display_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub is_active: bool,
}

impl Profile {
    /// Человекочитаемая подпись для TUI/отчётов.
    pub fn label(&self) -> String {
        let name = self
            .display_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.handle.clone());
        match &self.steam_id {
            Some(steam) => format!("{} [{}]", name, steam),
            None => name,
        }
    }
}

// ---------------------------------------------------------------------------
// Режимы CYBERSHOKE
// ---------------------------------------------------------------------------

/// Режим сервера CYBERSHOKE.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CsMode {
    Dm,
    DmPro,
    HsDm,
    PistolDm,
    Retake,
    Kz,
    Bhop,
    Surf,
    Awp,
    Unknown,
}

impl CsMode {
    pub const ALL: [CsMode; 10] = [
        CsMode::Dm,
        CsMode::DmPro,
        CsMode::HsDm,
        CsMode::PistolDm,
        CsMode::Retake,
        CsMode::Kz,
        CsMode::Bhop,
        CsMode::Surf,
        CsMode::Awp,
        CsMode::Unknown,
    ];

    /// Канонический ключ режима (в БД и JSON).
    pub fn as_str(&self) -> &'static str {
        match self {
            CsMode::Dm => "DM",
            CsMode::DmPro => "DM PRO",
            CsMode::HsDm => "HSDM",
            CsMode::PistolDm => "Pistol DM",
            CsMode::Retake => "Retake",
            CsMode::Kz => "KZ",
            CsMode::Bhop => "Bhop",
            CsMode::Surf => "Surf",
            CsMode::Awp => "AWP",
            CsMode::Unknown => "Unknown",
        }
    }

    /// Разбор режима из произвольной подписи сайта/JSON.
    pub fn parse(raw: &str) -> CsMode {
        let norm = normalize_token(raw);
        match norm.as_str() {
            "dm" | "deathmatch" | "freeforall" | "ffa" => CsMode::Dm,
            "dmpro" | "dmp" | "pro" | "dmproserver" => CsMode::DmPro,
            "hsdm" | "headshotonly" | "hs" | "hsdmpro" => CsMode::HsDm,
            "pistoldm" | "pistol" | "pistols" | "pistolonly" => CsMode::PistolDm,
            "retake" | "retakes" | "retakedm" => CsMode::Retake,
            "kz" | "kreedz" | "climb" => CsMode::Kz,
            "bhop" | "bunnyhop" | "bhopdm" => CsMode::Bhop,
            "surf" | "surfing" => CsMode::Surf,
            "awp" | "awponly" | "awpdm" | "awp15" => CsMode::Awp,
            _ => CsMode::Unknown,
        }
    }

    /// Является ли режим «мясом»: стрельба по живым игрокам без раундов.
    pub fn is_deathmatch(&self) -> bool {
        matches!(
            self,
            CsMode::Dm | CsMode::DmPro | CsMode::HsDm | CsMode::PistolDm | CsMode::Awp
        )
    }

    /// Идёт ли режим в зачёт дневной цели 250 киллов.
    pub fn counts_for_dm_target(&self) -> bool {
        self.is_deathmatch()
    }

    /// Режим на движения (KZ/Bhop/Surf) — разминочный пул для рук.
    pub fn is_movement(&self) -> bool {
        matches!(self, CsMode::Kz | CsMode::Bhop | CsMode::Surf)
    }

    /// Порядок сортировки в отчётах: сначала DM-режимы, потом остальные.
    pub fn sort_rank(&self) -> u8 {
        match self {
            CsMode::Dm => 0,
            CsMode::DmPro => 1,
            CsMode::HsDm => 2,
            CsMode::PistolDm => 3,
            CsMode::Awp => 4,
            CsMode::Retake => 5,
            CsMode::Kz => 6,
            CsMode::Bhop => 7,
            CsMode::Surf => 8,
            CsMode::Unknown => 9,
        }
    }
}

impl fmt::Display for CsMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Активности и сессии CYBERSHOKE
// ---------------------------------------------------------------------------

/// Один короткий отрезок активности CYBERSHOKE (как его отдаёт снимок профиля).
///
/// Из набора `CsActivity` нарезаются `CsSession` по порогу простоя.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CsActivity {
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub mode: CsMode,
    pub map: String,
    pub server: String,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub headshots: u32,
    pub damage: u32,
    /// Килы по оружию: ключ — канонический код (`ak47`, `m4a4`, `m4a1_s`, `awp`, `galil`, `deagle`, `pistols`).
    pub weapon_kills: BTreeMap<String, u32>,
}

impl CsActivity {
    /// Валидация одного отрезка активности.
    pub fn validate(&self) -> AppResult<()> {
        if self.ended_at < self.started_at {
            return Err(AppError::validation(format!(
                "активность {} заканчивается раньше начала ({})",
                self.mode, self.started_at
            )));
        }
        let minutes = (self.ended_at - self.started_at).num_minutes();
        if minutes > 24 * 60 {
            return Err(AppError::validation(format!(
                "активность {} длится {minutes} мин — это больше суток, проверьте снимок",
                self.mode
            )));
        }
        if self.headshots > self.kills.saturating_mul(3) {
            return Err(AppError::validation(format!(
                "хедшотов ({}) больше, чем разумно при {} киллах",
                self.headshots, self.kills
            )));
        }
        Ok(())
    }

    pub fn duration_minutes(&self) -> i64 {
        (self.ended_at - self.started_at).num_minutes().max(0)
    }

    /// Детерминированный ключ дедупликации для таблицы активностей.
    pub fn dedupe_key(&self) -> String {
        format!(
            "cs|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.started_at.timestamp(),
            self.ended_at.timestamp(),
            self.mode.as_str(),
            self.map,
            self.server,
            self.kills,
            self.deaths,
            self.headshots,
            self.assists
        )
    }
}

/// Классификация сессии CYBERSHOKE относительно матчей FACEIT дня.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionClass {
    /// Разминка до первой катки дня.
    PreMatchWarmup,
    /// Перерыв между катками.
    BetweenMatches,
    /// Добивка после последней катки.
    PostMatchCooldown,
    /// Отдельная тренировка (без каток в этот день или вне окна).
    StandaloneGrind,
}

impl SessionClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionClass::PreMatchWarmup => "pre_match_warmup",
            SessionClass::BetweenMatches => "between_matches",
            SessionClass::PostMatchCooldown => "post_match_cooldown",
            SessionClass::StandaloneGrind => "standalone_grind",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match normalize_token(raw).as_str() {
            "prematchwarmup" | "warmup" => Some(SessionClass::PreMatchWarmup),
            "betweenmatches" | "between" => Some(SessionClass::BetweenMatches),
            "postmatchcooldown" | "cooldown" => Some(SessionClass::PostMatchCooldown),
            "standalonegrind" | "standalone" | "grind" => Some(SessionClass::StandaloneGrind),
            _ => None,
        }
    }

    pub fn ru(&self) -> &'static str {
        match self {
            SessionClass::PreMatchWarmup => "разминка до катки",
            SessionClass::BetweenMatches => "между катками",
            SessionClass::PostMatchCooldown => "добивка после каток",
            SessionClass::StandaloneGrind => "отдельная тренировка",
        }
    }
}

impl fmt::Display for SessionClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Сессия CYBERSHOKE, полученная склейкой активностей.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CsSession {
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub mode: CsMode,
    pub map: String,
    pub server: String,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub headshots: u32,
    pub damage: u32,
    pub weapon_kills: BTreeMap<String, u32>,
    pub activity_count: usize,
    pub classification: SessionClass,
    /// Игровой день, к которому отнесена сессия.
    pub game_day: NaiveDate,
}

impl CsSession {
    pub fn duration_minutes(&self) -> i64 {
        (self.ended_at - self.started_at).num_minutes().max(0)
    }

    pub fn duration_hours(&self) -> f64 {
        (self.ended_at - self.started_at).num_seconds().max(0) as f64 / 3600.0
    }

    /// Итог сессии без классификации (классификация зависит от FACEIT).
    pub fn classify(&mut self, class: SessionClass) {
        self.classification = class;
    }
}

// ---------------------------------------------------------------------------
// FACEIT
// ---------------------------------------------------------------------------

/// Сторона, за которую стартовал игрок.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    T,
    Ct,
}

impl Side {
    pub fn as_str(&self) -> &'static str {
        match self {
            Side::T => "T",
            Side::Ct => "CT",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match normalize_token(raw).as_str() {
            "t" | "terrorist" | "terrorists" => Some(Side::T),
            "ct" | "counterterrorist" | "counterterrorists" => Some(Side::Ct),
            _ => None,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Исход матча.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchOutcome {
    Win,
    Loss,
    Draw,
}

impl MatchOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            MatchOutcome::Win => "win",
            MatchOutcome::Loss => "loss",
            MatchOutcome::Draw => "draw",
        }
    }

    pub fn parse(raw: &str) -> MatchOutcome {
        match normalize_token(raw).as_str() {
            "win" | "won" | "victory" | "w" | "1" | "teamwin" => MatchOutcome::Win,
            "loss" | "lost" | "defeat" | "l" | "0" | "teamloss" => MatchOutcome::Loss,
            "draw" | "tie" | "d" => MatchOutcome::Draw,
            _ => MatchOutcome::Draw,
        }
    }

    pub fn ru(&self) -> &'static str {
        match self {
            MatchOutcome::Win => "победа",
            MatchOutcome::Loss => "поражение",
            MatchOutcome::Draw => "ничья",
        }
    }
}

/// Состояние, в котором игрок провёл матч (ставится вручную или по эвристике).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchState {
    Focused,
    Autopilot,
    Tired,
    Tilted,
}

impl MatchState {
    pub const ALL: [MatchState; 4] = [
        MatchState::Focused,
        MatchState::Autopilot,
        MatchState::Tired,
        MatchState::Tilted,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            MatchState::Focused => "focused",
            MatchState::Autopilot => "autopilot",
            MatchState::Tired => "tired",
            MatchState::Tilted => "tilted",
        }
    }

    pub fn parse(raw: &str) -> AppResult<Self> {
        match normalize_token(raw).as_str() {
            "focused" | "focus" | "вфокусе" => Ok(MatchState::Focused),
            "autopilot" | "auto" => Ok(MatchState::Autopilot),
            "tired" | "устал" => Ok(MatchState::Tired),
            "tilted" | "tilt" | "тильт" => Ok(MatchState::Tilted),
            other => Err(AppError::validation(format!(
                "неизвестное состояние матча `{other}` (focused/autopilot/tired/tilted)"
            ))),
        }
    }

    pub fn ru(&self) -> &'static str {
        match self {
            MatchState::Focused => "в фокусе",
            MatchState::Autopilot => "на автопилоте",
            MatchState::Tired => "уставший",
            MatchState::Tilted => "тильт",
        }
    }

    /// Тильт/усталость — сигнал для анти-тильта.
    pub fn is_negative(&self) -> bool {
        matches!(self, MatchState::Tilted | MatchState::Tired)
    }
}

/// Энтри-статистика за одну сторону (T или CT).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryStats {
    /// Энтри-попытки (первый контакт раунда с участием игрока).
    pub attempts: u32,
    /// Энтри-убийства (первый килл раунда на его счету).
    pub kills: u32,
    /// Первые смерти (умер первым в раунде).
    pub first_deaths: u32,
    /// Размены: его смерть разменяна партнёром.
    pub trades: u32,
}

impl EntryStats {
    pub fn new(attempts: u32, kills: u32, first_deaths: u32, trades: u32) -> Self {
        EntryStats {
            attempts,
            kills,
            first_deaths,
            trades: trades.min(first_deaths),
        }
    }

    pub fn add(&mut self, other: EntryStats) {
        self.attempts = self.attempts.saturating_add(other.attempts);
        self.kills = self.kills.saturating_add(other.kills);
        self.first_deaths = self.first_deaths.saturating_add(other.first_deaths);
        self.trades = self.trades.saturating_add(other.trades).min(self.first_deaths);
    }

    pub fn diff(&self) -> i64 {
        self.kills as i64 - self.first_deaths as i64
    }
}

/// Полный матч FACEIT с посчитанной статистикой игрока.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaceitMatch {
    /// Внутренний ID матча FACEIT (`1-xxxx`); для офлайн-выгрузок может быть пустым.
    pub match_id: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub map: String,
    pub side_start: Side,
    pub score: String,
    pub outcome: MatchOutcome,
    pub kills: u32,
    pub assists: u32,
    pub deaths: u32,
    pub damage: u32,
    pub rounds: u32,
    pub headshots: u32,
    pub multi_2k: u32,
    pub multi_3k: u32,
    pub multi_4k: u32,
    pub multi_5k: u32,
    pub entry_t: EntryStats,
    pub entry_ct: EntryStats,
    pub elo_before: Option<i32>,
    pub elo_after: Option<i32>,
    pub state: MatchState,
    /// Откуда пришли данные: `api`, `public`, `import`.
    pub source: String,
}

impl FaceitMatch {
    pub const KNOWN_MAPS: [&'static str; 7] = [
        "Mirage", "Dust2", "Inferno", "Ancient", "Anubis", "Nuke", "Train",
    ];

    /// Валидация матча: длительности, счётчики, карта.
    pub fn validate(&self) -> AppResult<()> {
        if self.finished_at < self.started_at {
            return Err(AppError::import(format!(
                "матч {}: finished_at раньше started_at",
                self.display_id()
            )));
        }
        let secs = self.raw_seconds();
        if secs < MIN_MATCH_SECONDS {
            return Err(AppError::import(format!(
                "матч {}: длительность {secs} c меньше минимальной ({MIN_MATCH_SECONDS} c) — похоже на обрыв или ошибку выгрузки", MIN_MATCH_SECONDS = MIN_MATCH_SECONDS,
                self.display_id()
            )));
        }
        if secs > MAX_MATCH_SECONDS {
            return Err(AppError::import(format!(
                "матч {}: длительность {secs} c больше максимальной ({MAX_MATCH_SECONDS} c) — выброс", MAX_MATCH_SECONDS = MAX_MATCH_SECONDS,
                self.display_id()
            )));
        }
        if self.deaths > 300 || self.kills > 300 {
            return Err(AppError::import(format!(
                "матч {}: неправдоподобные киллы/смерти ({}/{})",
                self.display_id(),
                self.kills,
                self.deaths
            )));
        }
        if self.headshots > self.kills.saturating_mul(3) {
            return Err(AppError::import(format!(
                "матч {}: хедшотов больше, чем киллов",
                self.display_id()
            )));
        }
        if self.entry_t.kills > self.entry_t.attempts || self.entry_ct.kills > self.entry_ct.attempts {
            return Err(AppError::import(format!(
                "матч {}: энтри-убийств больше, чем попыток",
                self.display_id()
            )));
        }
        Ok(())
    }

    /// Сырая длительность в секундах.
    pub fn raw_seconds(&self) -> i64 {
        (self.finished_at - self.started_at).num_seconds()
    }

    /// Чистое игровое время матча с защитой от выбросов.
    pub fn net_seconds(&self) -> i64 {
        self.raw_seconds().clamp(MIN_MATCH_SECONDS, MAX_MATCH_SECONDS)
    }

    pub fn display_id(&self) -> String {
        if self.match_id.trim().is_empty() {
            format!(
                "{} {} {}",
                self.started_at.format("%Y-%m-%d %H:%M"),
                self.map,
                self.score
            )
        } else {
            self.match_id.clone()
        }
    }

    pub fn multi_kills(&self) -> u32 {
        self.multi_2k
            .saturating_add(self.multi_3k)
            .saturating_add(self.multi_4k)
            .saturating_add(self.multi_5k)
    }

    pub fn is_win(&self) -> bool {
        self.outcome == MatchOutcome::Win
    }

    /// Ключ дедупликации для таблицы матчей.
    pub fn dedupe_key(&self) -> String {
        let id = self.match_id.trim();
        if !id.is_empty() {
            format!("faceit|{id}")
        } else {
            format!(
                "faceit|{}|{}|{}|{}|{}",
                self.started_at.timestamp(),
                self.map,
                self.kills,
                self.deaths,
                self.rounds
            )
        }
    }

    /// Дата игрового дня матча по часам игрока.
    pub fn game_day(&self, clock: &GameClock) -> NaiveDate {
        clock.game_day(self.started_at)
    }

    pub fn ended_day(&self, clock: &GameClock) -> NaiveDate {
        clock.game_day(self.finished_at)
    }
}

/// Дневная сводка FACEIT (наигрыш, паузы, окно сессии).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaceitDaySummary {
    pub day: NaiveDate,
    pub match_count: usize,
    /// Суммарное чистое игровое время матчей (без пересечений).
    pub net_play_seconds: i64,
    /// От старта первого матча до конца последнего.
    pub session_span_seconds: i64,
    /// Суммарные паузы/поиск между матчами.
    pub pause_seconds: i64,
    pub first_start: Option<DateTime<Utc>>,
    pub last_end: Option<DateTime<Utc>>,
    /// Количество пересекающихся интервалов, которые пришлось схлопнуть.
    pub overlaps_fixed: usize,
}

impl FaceitDaySummary {
    pub fn empty(day: NaiveDate) -> Self {
        FaceitDaySummary {
            day,
            match_count: 0,
            net_play_seconds: 0,
            session_span_seconds: 0,
            pause_seconds: 0,
            first_start: None,
            last_end: None,
            overlaps_fixed: 0,
        }
    }

    pub fn net_hours(&self) -> f64 {
        self.net_play_seconds as f64 / 3600.0
    }

    pub fn pause_minutes(&self) -> i64 {
        self.pause_seconds / 60
    }
}

/// Итоги дня: FACEIT + CYBERSHOKE.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayTotals {
    pub day: NaiveDate,
    pub faceit: FaceitDaySummary,
    /// Суммарное время сессий CYBERSHOKE (минуты, без пересечений между сессиями).
    pub cs_minutes: i64,
    /// DM-киллы за день (все DM-режимы + AWP DM).
    pub dm_kills: u32,
    /// Общее время дня: FACEIT + CYBERSHOKE без двойного счёта.
    pub total_seconds: i64,
    /// Сколько DM-киллов набрано до первого матча FACEIT.
    pub dm_kills_before_first_match: u32,
    pub has_full_warmup: bool,
}

impl DayTotals {
    pub fn total_hours(&self) -> f64 {
        self.total_seconds as f64 / 3600.0
    }

    pub fn faceit_hours(&self) -> f64 {
        self.faceit.net_hours()
    }

    pub fn cs_hours(&self) -> f64 {
        self.cs_minutes as f64 / 60.0
    }
}

// ---------------------------------------------------------------------------
// Разминка, сон, сенса, ошибки, челлендж
// ---------------------------------------------------------------------------

/// Откуда взялось число киллов разминки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarmupSource {
    /// Посчитано автоматически из DM-сессий до первой катки.
    Sessions,
    /// Добавлено вручную (`warmup add`).
    Manual,
}

impl WarmupSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            WarmupSource::Sessions => "sessions",
            WarmupSource::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> AppResult<Self> {
        match normalize_token(raw).as_str() {
            "sessions" | "auto" => Ok(WarmupSource::Sessions),
            "manual" | "user" => Ok(WarmupSource::Manual),
            other => Err(AppError::validation(format!(
                "неизвестный источник разминки `{other}`"
            ))),
        }
    }
}

/// Запись о разминке за игровой день.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WarmupSample {
    pub game_day: NaiveDate,
    pub kills: u32,
    pub source: WarmupSource,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

/// Лог сна.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SleepLog {
    pub id: i64,
    /// Игровой день, к которому относится ночь (день подъёма).
    pub game_day: NaiveDate,
    pub bed_at: DateTime<Utc>,
    pub wake_at: DateTime<Utc>,
    pub duration_minutes: i64,
    /// Самочувствие 1..5.
    pub wellbeing: u8,
    pub note: String,
}

impl SleepLog {
    pub fn validate(&self) -> AppResult<()> {
        if self.wake_at <= self.bed_at {
            return Err(AppError::validation(
                "подъём должен быть позже отбоя (учтите, что время хранится в UTC)",
            ));
        }
        let minutes = (self.wake_at - self.bed_at).num_minutes();
        if !(60..=16 * 60).contains(&minutes) {
            return Err(AppError::validation(format!(
                "длительность сна {minutes} мин вне разумных границ 60..960"
            )));
        }
        if !(1..=5).contains(&self.wellbeing) {
            return Err(AppError::validation(
                "самочувствие задаётся числом 1..5 (1 — разбитый, 5 — свежий)",
            ));
        }
        Ok(())
    }
}

/// Зафиксированная сенса/DPI за день (дисциплина настроек).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensEntry {
    pub id: i64,
    pub game_day: NaiveDate,
    pub dpi: u32,
    pub sens: f64,
    pub edpi: f64,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

impl SensEntry {
    pub fn new(game_day: NaiveDate, dpi: u32, sens: f64, note: String, now: DateTime<Utc>) -> AppResult<Self> {
        if !(100..=32_000).contains(&dpi) {
            return Err(AppError::validation("DPI должен быть в диапазоне 100..32000"));
        }
        if !(0.1..=20.0).contains(&sens) {
            return Err(AppError::validation("sens должен быть в диапазоне 0.1..20.0"));
        }
        let edpi = compute_edpi(dpi, sens);
        Ok(SensEntry {
            id: 0,
            game_day,
            dpi,
            sens,
            edpi,
            note,
            created_at: now,
        })
    }
}

/// eDPI = DPI * sens (округление до 2 знаков).
pub fn compute_edpi(dpi: u32, sens: f64) -> f64 {
    let raw = dpi as f64 * sens;
    (raw * 100.0).round() / 100.0
}

/// Категория ошибки (база ошибок).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MistakeCategory {
    /// Выстрел раньше времени, до полной остановки.
    EarlyFire,
    /// Спрей ушёл высоко (не дотянул спуск).
    SprayHigh,
    /// Замер после энтри вместо смены позиции.
    FreezeAfterEntry,
    /// Выход без утилиты/без прикрытия (сухой пик).
    DryPeek,
    /// Паника в ближнем бою.
    CloseRangePanic,
    /// Повторный пик на тильте.
    TiltRepeek,
}

impl MistakeCategory {
    pub const ALL: [MistakeCategory; 6] = [
        MistakeCategory::EarlyFire,
        MistakeCategory::SprayHigh,
        MistakeCategory::FreezeAfterEntry,
        MistakeCategory::DryPeek,
        MistakeCategory::CloseRangePanic,
        MistakeCategory::TiltRepeek,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            MistakeCategory::EarlyFire => "early_fire",
            MistakeCategory::SprayHigh => "spray_high",
            MistakeCategory::FreezeAfterEntry => "freeze_after_entry",
            MistakeCategory::DryPeek => "dry_peek",
            MistakeCategory::CloseRangePanic => "close_range_panic",
            MistakeCategory::TiltRepeek => "tilt_repeek",
        }
    }

    pub fn parse(raw: &str) -> AppResult<Self> {
        let norm = normalize_token(raw);
        for cat in MistakeCategory::ALL {
            if normalize_token(cat.as_str()) == norm {
                return Ok(cat);
            }
        }
        Err(AppError::validation(format!(
            "неизвестная категория ошибки `{raw}`. Доступно: {}",
            MistakeCategory::ALL
                .iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )))
    }

    pub fn ru(&self) -> &'static str {
        match self {
            MistakeCategory::EarlyFire => "ранний выстрел",
            MistakeCategory::SprayHigh => "спрей ушёл вверх",
            MistakeCategory::FreezeAfterEntry => "замер после энтри",
            MistakeCategory::DryPeek => "сухой пик",
            MistakeCategory::CloseRangePanic => "паника в близком бою",
            MistakeCategory::TiltRepeek => "повторный пик на тильте",
        }
    }

    /// Какая тренировочная задача лечит эту ошибку.
    pub fn coach_task(&self) -> CoachTask {
        match self {
            MistakeCategory::EarlyFire => CoachTask::FirstBullet,
            MistakeCategory::SprayHigh => CoachTask::SprayPullDown,
            MistakeCategory::FreezeAfterEntry => CoachTask::MicroAdjust,
            MistakeCategory::DryPeek => CoachTask::CounterStrafe,
            MistakeCategory::CloseRangePanic => CoachTask::MicroAdjust,
            MistakeCategory::TiltRepeek => CoachTask::MovementKz,
        }
    }
}

impl fmt::Display for MistakeCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Запись об ошибке, замеченной вручную (или из демо-разбора).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mistake {
    pub id: i64,
    pub game_day: NaiveDate,
    pub created_at: DateTime<Utc>,
    pub category: MistakeCategory,
    pub map: String,
    pub round_no: Option<u32>,
    pub tick: Option<i64>,
    pub match_ref: String,
    pub note: String,
    pub fixed: bool,
}

/// Главная задача на следующую разминку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoachTask {
    /// Микро-корректировки прицела и позиции.
    MicroAdjust,
    /// Отработка спрей-контроля (спуск вниз).
    SprayPullDown,
    /// Контр-стрейф: стоп перед выстрелом.
    CounterStrafe,
    /// Первый выстрел / первый контакт.
    FirstBullet,
    /// AWP-флик.
    AwpFlick,
    /// Движение (KZ/Bhop) для рук и стабильности.
    MovementKz,
}

impl CoachTask {
    pub const ALL: [CoachTask; 6] = [
        CoachTask::MicroAdjust,
        CoachTask::SprayPullDown,
        CoachTask::CounterStrafe,
        CoachTask::FirstBullet,
        CoachTask::AwpFlick,
        CoachTask::MovementKz,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            CoachTask::MicroAdjust => "micro_adjust",
            CoachTask::SprayPullDown => "spray_pull_down",
            CoachTask::CounterStrafe => "counter_strafe",
            CoachTask::FirstBullet => "first_bullet",
            CoachTask::AwpFlick => "awp_flick",
            CoachTask::MovementKz => "movement_kz",
        }
    }

    pub fn ru(&self) -> &'static str {
        match self {
            CoachTask::MicroAdjust => "микро-корректировки",
            CoachTask::SprayPullDown => "спрей: доводить вниз",
            CoachTask::CounterStrafe => "контр-стрейф перед выстрелом",
            CoachTask::FirstBullet => "первый выстрел",
            CoachTask::AwpFlick => "AWP-флик",
            CoachTask::MovementKz => "движение KZ",
        }
    }

    /// Конкретное упражнение под задачу.
    pub fn drill(&self) -> &'static str {
        match self {
            CoachTask::MicroAdjust => {
                "HSDM 50 киллов строго в голову на средней дистанции, после каждого килла — смена позиции"
            }
            CoachTask::SprayPullDown => {
                "DM 50 киллов AK с доводкой спрея в грудь на 15–20 м, стены не трогаем"
            }
            CoachTask::CounterStrafe => {
                "Pistol DM 40 киллов: стоп контр-стрейфом, выстрел только после полной остановки"
            }
            CoachTask::FirstBullet => {
                "HSDM 60 киллов с одной пулей: промах — ресет позиции, без добивания спреем"
            }
            CoachTask::AwpFlick => "AWP DM 30 киллов: флик на один угол, без перенаводки",
            CoachTask::MovementKz => "KZ 10–12 минут: базовые прыжки, руки и посадка кисти",
        }
    }
}

impl fmt::Display for CoachTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 30-дневный челлендж.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    pub started_on: NaiveDate,
    pub days: u32,
    pub target_kills: u32,
}

impl Challenge {
    pub fn default_from(started_on: NaiveDate) -> Self {
        Challenge {
            started_on,
            days: CHALLENGE_DAYS,
            target_kills: CHALLENGE_TARGET_KILLS,
        }
    }

    /// Последний день челленджа.
    pub fn end_day(&self) -> NaiveDate {
        let span = self.days.saturating_sub(1) as i64;
        self.started_on
            .checked_add_signed(Duration::days(span))
            .unwrap_or(self.started_on)
    }

    /// Номер дня челленджа для даты (1..=days), либо None, если дата вне цикла.
    pub fn day_index(&self, day: NaiveDate) -> Option<u32> {
        let diff = (day - self.started_on).num_days();
        if diff < 0 || diff >= self.days as i64 {
            None
        } else {
            Some(diff as u32 + 1)
        }
    }

    pub fn daily_target(&self) -> u32 {
        if self.days == 0 {
            DAILY_DM_TARGET
        } else {
            (self.target_kills + self.days - 1) / self.days
        }
    }
}

/// Прогресс челленджа на дату `today`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChallengeProgress {
    pub challenge: Challenge,
    pub today: NaiveDate,
    pub day_index: u32,
    pub total_kills: u32,
    pub target_kills: u32,
    /// Сколько киллов должно быть к концу сегодняшнего дня по линейному графику.
    pub expected_kills: u32,
    /// total - expected (положительное — опережение).
    pub delta_kills: i64,
    /// Серия дней с выполненной целью (1 день отдыха в неделю не ломает серию).
    pub streak_days: u32,
    /// Дней подряд выполнена цель, включая дни отдыха как «мягкие».
    pub perfect_days: u32,
    pub rest_days_used: u32,
    /// Прогноз даты закрытия цели при текущем среднем темпе.
    pub forecast_close: Option<NaiveDate>,
    /// Средний темп киллов за прошедшие дни.
    pub avg_daily_kills: f64,
    pub completed: bool,
    pub days_left: u32,
}

// ---------------------------------------------------------------------------
// Демо-разбор
// ---------------------------------------------------------------------------

/// Тип события демо-файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DemoEventType {
    Kill,
    Death,
    Assist,
    Trade,
    Entry,
    Utility,
    Damage,
    Unknown,
}

impl DemoEventType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DemoEventType::Kill => "kill",
            DemoEventType::Death => "death",
            DemoEventType::Assist => "assist",
            DemoEventType::Trade => "trade",
            DemoEventType::Entry => "entry",
            DemoEventType::Utility => "utility",
            DemoEventType::Damage => "damage",
            DemoEventType::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match normalize_token(raw).as_str() {
            "kill" | "playerdeath" | "death_kill" => DemoEventType::Kill,
            "death" | "victim" | "died" => DemoEventType::Death,
            "assist" => DemoEventType::Assist,
            "trade" | "traded" => DemoEventType::Trade,
            "entry" | "firstkill" | "entry_kill" => DemoEventType::Entry,
            "utility" | "grenade" | "flash" | "smoke" => DemoEventType::Utility,
            "damage" | "hurt" => DemoEventType::Damage,
            _ => DemoEventType::Unknown,
        }
    }
}

/// Событие демо, привязанное к раунду и тику.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemoEvent {
    pub round: u32,
    pub tick: i64,
    pub event_type: DemoEventType,
    pub attacker: Option<String>,
    pub victim: Option<String>,
    pub weapon: Option<String>,
    pub damage: Option<u32>,
    /// Позиция в мире [x, y, z], если есть.
    pub position: Option<[f64; 3]>,
    /// Смерть разменяна партнёром.
    pub traded: bool,
    /// Секунды от начала раунда (если в выгрузке их нет — считаем из тика).
    pub seconds_into_round: Option<f64>,
}

impl DemoEvent {
    pub fn seconds_from_tick(&self, tick_rate: u32) -> f64 {
        if let Some(secs) = self.seconds_into_round {
            return secs;
        }
        let rate = if tick_rate == 0 { 64 } else { tick_rate };
        self.tick as f64 / rate as f64
    }
}

/// Итог раунда из демо (если выгрузка его содержит).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemoRoundInfo {
    pub round: u32,
    /// Победившая сторона.
    pub winner: Option<Side>,
    /// Сторона, за которую играл разбираемый игрок в этом раунде.
    #[serde(default)]
    pub player_side: Option<Side>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Разобранный демо-файл.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemoFile {
    pub match_ref: String,
    pub map: String,
    pub player: Option<String>,
    pub tick_rate: Option<u32>,
    pub events: Vec<DemoEvent>,
    pub rounds: Vec<DemoRoundInfo>,
}

/// Готовая строка разбора: раунд, тик и консольная команда.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewTick {
    pub round: u32,
    pub tick: i64,
    pub command: String,
    pub reason: String,
    pub seconds_into_round: f64,
    pub weapon: String,
}

// ---------------------------------------------------------------------------
// Часовой пояс и игровой день
// ---------------------------------------------------------------------------

/// Часовой пояс игрока + граница игрового дня.
///
/// Используется фиксированное смещение (без DST): для `Asia/Yekaterinburg`
/// (UTC+5, без перехода на летнее время) это точное поведение, а для зон с DST
/// пользователь задаёт смещение явно через `config set-tz`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameClock {
    pub offset_minutes: i32,
    pub boundary_hour: u32,
}

impl Default for GameClock {
    fn default() -> Self {
        GameClock {
            offset_minutes: DEFAULT_UTC_OFFSET_MINUTES,
            boundary_hour: DEFAULT_DAY_BOUNDARY_HOUR,
        }
    }
}

impl GameClock {
    pub fn new(offset_minutes: i32, boundary_hour: u32) -> AppResult<Self> {
        if !(-720..=840).contains(&offset_minutes) || offset_minutes % 15 != 0 {
            return Err(AppError::timezone(format!(
                "смещение {offset_minutes} мин некорректно (диапазон -720..840, кратно 15 минутам)"
            )));
        }
        if boundary_hour > 23 {
            return Err(AppError::timezone(
                "граница игрового дня задаётся часом 0..23",
            ));
        }
        Ok(GameClock {
            offset_minutes,
            boundary_hour,
        })
    }

    pub fn from_config(cfg: &Config) -> AppResult<Self> {
        GameClock::new(cfg.utc_offset_minutes, cfg.day_boundary_hour)
    }

    pub fn fixed_offset(&self) -> FixedOffset {
        let secs = self.offset_minutes.saturating_mul(60);
        match FixedOffset::east_opt(secs) {
            Some(offset) => offset,
            // Недостижимо: смещение валидируется в `GameClock::new`.
            // Ноль UTC получаем как смещение эпохи, без паники и без `unwrap`.
            None => DateTime::<Utc>::UNIX_EPOCH.fixed_offset(),
        }
    }

    /// Локальное время игрока.
    pub fn local(&self, ts: DateTime<Utc>) -> DateTime<FixedOffset> {
        ts.with_timezone(&self.fixed_offset())
    }

    /// Игровой день для момента времени: до `boundary_hour` относится к прошлым суткам.
    pub fn game_day(&self, ts: DateTime<Utc>) -> NaiveDate {
        let local = self.local(ts);
        if local.hour() < self.boundary_hour {
            local
                .date_naive()
                .pred_opt()
                .unwrap_or_else(|| local.date_naive())
        } else {
            local.date_naive()
        }
    }

    /// Начало игрового дня в UTC.
    pub fn day_start_utc(&self, day: NaiveDate) -> AppResult<DateTime<Utc>> {
        let time = NaiveTime::from_hms_opt(self.boundary_hour.min(23), 0, 0)
            .ok_or_else(|| AppError::timezone("не удалось собрать время начала дня"))?;
        let naive = day.and_time(time);
        let offset = self.fixed_offset();
        let local = offset
            .from_local_datetime(&naive)
            .single()
            .ok_or_else(|| AppError::timezone("неоднозначное локальное время начала дня"))?;
        Ok(local.with_timezone(&Utc))
    }

    /// Полуинтервал игрового дня `[start, end)` в UTC.
    pub fn day_bounds_utc(&self, day: NaiveDate) -> AppResult<(DateTime<Utc>, DateTime<Utc>)> {
        let start = self.day_start_utc(day)?;
        let end = start
            .checked_add_signed(Duration::days(1))
            .ok_or_else(|| AppError::timezone("переполнение при расчёте конца дня"))?;
        Ok((start, end))
    }

    pub fn today(&self, now: DateTime<Utc>) -> NaiveDate {
        self.game_day(now)
    }

    /// Метка дня: `2026-01-05 (пн)`.
    pub fn day_label(&self, day: NaiveDate) -> String {
        format!("{} ({})", day.format("%Y-%m-%d"), weekday_ru(day.weekday()))
    }

    /// Локальное время ЧЧ:ММ.
    pub fn local_hm(&self, ts: DateTime<Utc>) -> String {
        self.local(ts).format("%H:%M").to_string()
    }

    /// Локальные дата-время без секунд.
    pub fn local_dt(&self, ts: DateTime<Utc>) -> String {
        self.local(ts).format("%Y-%m-%d %H:%M").to_string()
    }

    pub fn offset_label(&self) -> String {
        let sign = if self.offset_minutes < 0 { '-' } else { '+' };
        let abs = self.offset_minutes.abs();
        format!("UTC{}{:02}:{:02}", sign, abs / 60, abs % 60)
    }
}

/// Русское сокращение дня недели.
pub fn weekday_ru(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "пн",
        Weekday::Tue => "вт",
        Weekday::Wed => "ср",
        Weekday::Thu => "чт",
        Weekday::Fri => "пт",
        Weekday::Sat => "сб",
        Weekday::Sun => "вс",
    }
}

/// Разбор имени часового пояса или явного смещения в минуты.
///
/// Поддерживаются: имена зон без DST (таблица ниже), `UTC+5`, `GMT-03:30`,
/// `+05:00`, `300` (минуты).
pub fn resolve_timezone_offset(name: &str) -> AppResult<i32> {
    let raw = name.trim();
    if raw.is_empty() {
        return Err(AppError::timezone("пустое имя часового пояса"));
    }
    let norm = normalize_token(raw);
    let table: [(&str, i32); 30] = [
        ("asia/yekaterinburg", 300),
        ("yekaterinburg", 300),
        ("ekaterinburg", 300),
        ("tyumen", 300),
        ("asia/tyumen", 300),
        ("asia/almaty", 300),
        ("asia/tashkent", 300),
        ("asia/omsk", 360),
        ("asia/novosibirsk", 420),
        ("asia/krasnoyarsk", 420),
        ("asia/irkutsk", 480),
        ("asia/vladivostok", 600),
        ("asia/magadan", 660),
        ("asia/kamchatka", 720),
        ("asia/yakutsk", 540),
        ("asia/baku", 240),
        ("asia/yerevan", 240),
        ("asia/tbilisi", 240),
        ("asia/dubai", 240),
        ("asia/tokyo", 540),
        ("asia/seoul", 540),
        ("asia/shanghai", 480),
        ("europe/moscow", 180),
        ("europe/kaliningrad", 120),
        ("europe/samara", 240),
        ("europe/minsk", 180),
        ("europe/kiev", 120),
        ("europe/kyiv", 120),
        ("europe/london", 0),
        ("utc", 0),
    ];
    for (key, minutes) in table.iter() {
        if *key == norm {
            return Ok(*minutes);
        }
    }
    // Явное смещение: UTC+5, utc+05:30, gmt-3, +05:00, -0200, 300
    let mut candidate = norm.as_str();
    // Снимаем префиксы utc/gmt (в том числе повторные: `utcgmt+5`).
    loop {
        let mut stripped = false;
        for prefix in ["utc", "gmt"] {
            if let Some(rest) = candidate.strip_prefix(prefix) {
                candidate = rest;
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    if let Some(rest) = candidate.strip_prefix('+') {
        return parse_hhmm_offset(rest);
    }
    if let Some(rest) = candidate.strip_prefix('-') {
        let minutes = parse_hhmm_offset(rest)?;
        return Ok(-minutes);
    }
    if let Ok(minutes) = candidate.parse::<i32>() {
        if (-720..=840).contains(&minutes) {
            return Ok(minutes);
        }
    }
    Err(AppError::timezone(format!(
        "неизвестный часовой пояс `{raw}`. Укажите, например, Asia/Yekaterinburg, UTC+5 или +05:00"
    )))
}

fn parse_hhmm_offset(rest: &str) -> AppResult<i32> {
    let cleaned: String = rest
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == ':')
        .collect();
    if cleaned.is_empty() {
        return Err(AppError::timezone("после знака смещения нет числа"));
    }
    let (hours, minutes) = if let Some((h, m)) = cleaned.split_once(':') {
        (h.to_string(), m.to_string())
    } else if cleaned.len() <= 2 {
        (cleaned.clone(), "0".to_string())
    } else {
        let split = cleaned.len() - 2;
        (cleaned[..split].to_string(), cleaned[split..].to_string())
    };
    let h: i32 = hours
        .parse()
        .map_err(|_| AppError::timezone(format!("не разобрать часы смещения `{rest}`")))?;
    let m: i32 = minutes
        .parse()
        .map_err(|_| AppError::timezone(format!("не разобрать минуты смещения `{rest}`")))?;
    if h > 14 || m > 59 {
        return Err(AppError::timezone(format!("смещение `{rest}` вне диапазона")));
    }
    Ok(h * 60 + m)
}

// ---------------------------------------------------------------------------
// Конфигурация
// ---------------------------------------------------------------------------

/// Конфигурация приложения (хранится в таблице `config` SQLite).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub timezone_name: String,
    pub utc_offset_minutes: i32,
    pub day_boundary_hour: u32,
    pub idle_threshold_minutes: u32,
    pub daily_dm_target: u32,
    pub challenge_days: u32,
    pub challenge_target_kills: u32,
    pub daily_match_min: u32,
    pub daily_match_max: u32,
    pub session_reminder_minutes: u32,
    pub min_match_seconds: i64,
    pub max_match_seconds: i64,
    pub rate_limit_ms: u64,
    pub http_timeout_secs: u64,
    pub http_retries: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            timezone_name: DEFAULT_TIMEZONE.to_string(),
            utc_offset_minutes: DEFAULT_UTC_OFFSET_MINUTES,
            day_boundary_hour: DEFAULT_DAY_BOUNDARY_HOUR,
            idle_threshold_minutes: DEFAULT_IDLE_THRESHOLD_MINUTES,
            daily_dm_target: DAILY_DM_TARGET,
            challenge_days: CHALLENGE_DAYS,
            challenge_target_kills: CHALLENGE_TARGET_KILLS,
            daily_match_min: DAILY_MATCH_MIN,
            daily_match_max: DAILY_MATCH_MAX,
            session_reminder_minutes: DEFAULT_SESSION_REMINDER_MINUTES,
            min_match_seconds: MIN_MATCH_SECONDS,
            max_match_seconds: MAX_MATCH_SECONDS,
            rate_limit_ms: DEFAULT_RATE_LIMIT_MS,
            http_timeout_secs: DEFAULT_HTTP_TIMEOUT_SECS,
            http_retries: DEFAULT_HTTP_RETRIES,
        }
    }
}

impl Config {
    pub const KEYS: [&'static str; 15] = [
        "timezone_name",
        "utc_offset_minutes",
        "day_boundary_hour",
        "idle_threshold_minutes",
        "daily_dm_target",
        "challenge_days",
        "challenge_target_kills",
        "daily_match_min",
        "daily_match_max",
        "session_reminder_minutes",
        "min_match_seconds",
        "max_match_seconds",
        "rate_limit_ms",
        "http_timeout_secs",
        "http_retries",
    ];

    /// Прочитать значение ключа в виде строки (для CLI `config get`).
    pub fn get_key(&self, key: &str) -> Option<String> {
        match normalize_token(key).as_str() {
            "timezonename" | "tz" => Some(self.timezone_name.clone()),
            "utcoffsetminutes" | "offset" => Some(self.utc_offset_minutes.to_string()),
            "dayboundaryhour" => Some(self.day_boundary_hour.to_string()),
            "idlethresholdminutes" => Some(self.idle_threshold_minutes.to_string()),
            "dailydmtarget" => Some(self.daily_dm_target.to_string()),
            "challengedays" => Some(self.challenge_days.to_string()),
            "challengetargetkills" => Some(self.challenge_target_kills.to_string()),
            "dailymatchmin" => Some(self.daily_match_min.to_string()),
            "dailymatchmax" => Some(self.daily_match_max.to_string()),
            "sessionreminderminutes" => Some(self.session_reminder_minutes.to_string()),
            "minmatchseconds" => Some(self.min_match_seconds.to_string()),
            "maxmatchseconds" => Some(self.max_match_seconds.to_string()),
            "ratelimitms" => Some(self.rate_limit_ms.to_string()),
            "httptimeoutsecs" => Some(self.http_timeout_secs.to_string()),
            "httpretries" => Some(self.http_retries.to_string()),
            _ => None,
        }
    }

    /// Установить значение ключа из строки с валидацией.
    pub fn set_key(&mut self, key: &str, value: &str) -> AppResult<()> {
        let norm = normalize_token(key);
        let value = value.trim().to_string();
        match norm.as_str() {
            "timezonename" | "tz" => {
                let offset = resolve_timezone_offset(&value)?;
                GameClock::new(offset, self.day_boundary_hour)?;
                self.timezone_name = value;
                self.utc_offset_minutes = offset;
            }
            "utcoffsetminutes" | "offset" => {
                let minutes = parse_i32(&value, "utc_offset_minutes")?;
                GameClock::new(minutes, self.day_boundary_hour)?;
                self.utc_offset_minutes = minutes;
            }
            "dayboundaryhour" => {
                let hour = parse_u32(&value, "day_boundary_hour")?;
                if hour > 23 {
                    return Err(AppError::config("day_boundary_hour должен быть 0..23"));
                }
                self.day_boundary_hour = hour;
            }
            "idlethresholdminutes" => {
                let minutes = parse_u32(&value, "idle_threshold_minutes")?;
                if !(5..=240).contains(&minutes) {
                    return Err(AppError::config(
                        "idle_threshold_minutes должен быть в диапазоне 5..240",
                    ));
                }
                self.idle_threshold_minutes = minutes;
            }
            "dailydmtarget" => {
                let kills = parse_u32(&value, "daily_dm_target")?;
                if !(50..=2000).contains(&kills) {
                    return Err(AppError::config("daily_dm_target должен быть 50..2000"));
                }
                self.daily_dm_target = kills;
            }
            "challengedays" => {
                let days = parse_u32(&value, "challenge_days")?;
                if !(7..=180).contains(&days) {
                    return Err(AppError::config("challenge_days должен быть 7..180"));
                }
                self.challenge_days = days;
            }
            "challengetargetkills" => {
                let kills = parse_u32(&value, "challenge_target_kills")?;
                if !(500..=200_000).contains(&kills) {
                    return Err(AppError::config(
                        "challenge_target_kills должен быть 500..200000",
                    ));
                }
                self.challenge_target_kills = kills;
            }
            "dailymatchmin" => {
                let v = parse_u32(&value, "daily_match_min")?;
                if v > 20 {
                    return Err(AppError::config("daily_match_min должен быть 0..20"));
                }
                self.daily_match_min = v;
            }
            "dailymatchmax" => {
                let v = parse_u32(&value, "daily_match_max")?;
                if v > 30 || v < self.daily_match_min {
                    return Err(AppError::config(
                        "daily_match_max должен быть не меньше daily_match_min и не больше 30",
                    ));
                }
                self.daily_match_max = v;
            }
            "sessionreminderminutes" => {
                let v = parse_u32(&value, "session_reminder_minutes")?;
                if !(30..=600).contains(&v) {
                    return Err(AppError::config(
                        "session_reminder_minutes должен быть 30..600",
                    ));
                }
                self.session_reminder_minutes = v;
            }
            "minmatchseconds" => {
                let v = parse_i64(&value, "min_match_seconds")?;
                if !(60..=3600).contains(&v) {
                    return Err(AppError::config("min_match_seconds должен быть 60..3600"));
                }
                if v >= self.max_match_seconds {
                    return Err(AppError::config(
                        "min_match_seconds должен быть меньше max_match_seconds",
                    ));
                }
                self.min_match_seconds = v;
            }
            "maxmatchseconds" => {
                let v = parse_i64(&value, "max_match_seconds")?;
                if !(1200..=21_600).contains(&v) {
                    return Err(AppError::config("max_match_seconds должен быть 1200..21600"));
                }
                if v <= self.min_match_seconds {
                    return Err(AppError::config(
                        "max_match_seconds должен быть больше min_match_seconds",
                    ));
                }
                self.max_match_seconds = v;
            }
            "ratelimitms" => {
                let v = parse_u32(&value, "rate_limit_ms")? as u64;
                if v > 30_000 {
                    return Err(AppError::config("rate_limit_ms должен быть не больше 30000"));
                }
                self.rate_limit_ms = v;
            }
            "httptimeoutsecs" => {
                let v = parse_u32(&value, "http_timeout_secs")? as u64;
                if !(5..=120).contains(&v) {
                    return Err(AppError::config("http_timeout_secs должен быть 5..120"));
                }
                self.http_timeout_secs = v;
            }
            "httpretries" => {
                let v = parse_u32(&value, "http_retries")?;
                if v > 8 {
                    return Err(AppError::config("http_retries должен быть 0..8"));
                }
                self.http_retries = v;
            }
            _ => {
                return Err(AppError::config(format!(
                    "неизвестный ключ `{key}`. Доступные ключи: {}",
                    Config::KEYS.join(", ")
                )))
            }
        }
        Ok(())
    }

    /// Все пары ключ-значение для сохранения в БД.
    pub fn to_pairs(&self) -> Vec<(&'static str, String)> {
        Config::KEYS
            .iter()
            .map(|key| {
                let value = self.get_key(key).unwrap_or_default();
                (*key, value)
            })
            .collect()
    }

    pub fn clock(&self) -> AppResult<GameClock> {
        GameClock::new(self.utc_offset_minutes, self.day_boundary_hour)
    }
}

fn parse_u32(raw: &str, key: &str) -> AppResult<u32> {
    raw.parse::<u32>()
        .map_err(|_| AppError::config(format!("`{key}` ожидает целое число ≥ 0, получено `{raw}`")))
}

fn parse_i32(raw: &str, key: &str) -> AppResult<i32> {
    raw.parse::<i32>()
        .map_err(|_| AppError::config(format!("`{key}` ожидает целое число, получено `{raw}`")))
}

fn parse_i64(raw: &str, key: &str) -> AppResult<i64> {
    raw.parse::<i64>()
        .map_err(|_| AppError::config(format!("`{key}` ожидает целое число, получено `{raw}`")))
}

// ---------------------------------------------------------------------------
// Утилиты: нормализация строк, парсинг времени и JSON-значений
// ---------------------------------------------------------------------------

/// Нормализация токена: нижний регистр, без пробелов/подчёркиваний/дефисов/слэшей.
pub fn normalize_token(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-' | '\t' | '\n' | '\r' | '/' | '\\'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Разбор времени из строки: RFC3339, `YYYY-MM-DD HH:MM[:SS]`, `YYYY-MM-DD`, unix секунды.
pub fn parse_timestamp(raw: &str) -> AppResult<DateTime<Utc>> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(AppError::validation("пустая строка времени"));
    }
    if let Ok(ts) = DateTime::parse_from_rfc3339(value) {
        return Ok(ts.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, fmt) {
            return Ok(Utc.from_utc_datetime(&naive));
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| AppError::validation("не удалось собрать полночь"))?;
        return Ok(Utc.from_utc_datetime(&naive));
    }
    if let Ok(secs) = value.parse::<i64>() {
        let secs = if secs > 10_000_000_000 { secs / 1000 } else { secs };
        return DateTime::<Utc>::from_timestamp(secs, 0)
            .ok_or_else(|| AppError::validation(format!("unix-время `{value}` вне диапазона")));
    }
    Err(AppError::validation(format!(
        "не разобрать время `{raw}` (ожидается RFC3339 или `YYYY-MM-DD HH:MM:SS`)"
    )))
}

/// Время из JSON-значения: строка, unix-секунды, unix-миллисекунды.
pub fn json_timestamp(value: &Value) -> AppResult<DateTime<Utc>> {
    match value {
        Value::String(s) => parse_timestamp(s),
        Value::Number(n) => {
            if let Some(secs) = n.as_i64() {
                let secs = if secs > 10_000_000_000 { secs / 1000 } else { secs };
                DateTime::<Utc>::from_timestamp(secs, 0).ok_or_else(|| {
                    AppError::validation(format!("unix-время {secs} вне диапазона"))
                })
            } else {
                Err(AppError::validation("числовое время должно быть целым"))
            }
        }
        other => Err(AppError::validation(format!(
            "ожидали время строкой или числом, получили {other}"
        ))),
    }
}

/// Строковое значение JSON (числа приводятся к строке).
pub fn json_str(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Целое из JSON: число, строка, строка с суффиксом (`%`, `ms`).
pub fn json_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.round() as i64)),
        Value::String(s) => {
            let cleaned: String = s
                .trim()
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
                .collect();
            cleaned.parse::<i64>().ok()
        }
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }
}

/// Неотрицательное целое из JSON, с дефолтом.
pub fn json_u32(value: Option<&Value>, default: u32) -> u32 {
    match value.and_then(json_i64) {
        Some(v) if v > 0 => v.min(u32::MAX as i64) as u32,
        Some(_) => 0,
        None => default,
    }
}

/// Дробное из JSON.
pub fn json_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let cleaned: String = s
                .trim()
                .chars()
                .filter(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | ','))
                .collect();
            cleaned.replace(',', ".").parse::<f64>().ok()
        }
        _ => None,
    }
}

/// Булево из JSON (`true`, `1`, `"yes"`).
pub fn json_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_i64().map(|v| v != 0),
        Value::String(s) => match normalize_token(s).as_str() {
            "true" | "yes" | "y" | "1" | "да" => Some(true),
            "false" | "no" | "n" | "0" | "нет" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Достать значение по любому из ключей (регистронезависимо, без подчёркиваний).
pub fn pick<'a>(object: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for (key, value) in object.iter() {
        let norm = normalize_token(key);
        for wanted in keys {
            if norm == normalize_token(wanted) {
                return Some(value);
            }
        }
    }
    None
}

/// Форматирование числа с фиксированной точностью и защитой от NaN/inf.
pub fn fmt_f64(value: f64, precision: usize) -> String {
    if !value.is_finite() {
        return "—".to_string();
    }
    format!("{value:.precision$}", precision = precision)
}

/// Форматирование длительности в секундах как `Ч:ММ`.
pub fn fmt_hms(seconds: i64) -> String {
    let total = seconds.max(0);
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    format!("{hours}:{minutes:02}")
}

/// Форматирование минут как `Ч:ММ`.
pub fn fmt_minutes(minutes: i64) -> String {
    fmt_hms(minutes.max(0) * 60)
}

/// Единый формат хранения времени в БД: RFC3339 в UTC, секунды, суффикс `Z`.
///
/// Такой формат лексикографически сортируется так же, как хронологически,
/// что позволяет сравнивать его прямо в SQL.
pub fn fmt_ts(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `YYYY-MM-DD` для игрового дня.
pub fn fmt_day(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

/// Разбор `YYYY-MM-DD`.
pub fn parse_day(raw: &str) -> AppResult<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| AppError::validation(format!("не разобрать дату `{raw}` (ожидается YYYY-MM-DD)")))
}

/// Стабильный детерминированный хэш строки (FNV-1a 64) в hex.
pub fn stable_hash(input: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for byte in input.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:016x}")
}

/// Хэш с префиксом версии формата — чтобы будущие изменения схемы
/// не конфликтовали с уже сохранёнными ключами.
pub fn stable_hash_tagged(tag: &str, input: &str) -> String {
    stable_hash(&format!("{tag}\u{1f}{input}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(raw: &str) -> DateTime<Utc> {
        parse_timestamp(raw).expect("валидное время в тесте")
    }

    #[test]
    fn timezone_table_and_explicit_offset() {
        assert_eq!(resolve_timezone_offset("Asia/Yekaterinburg").unwrap(), 300);
        assert_eq!(resolve_timezone_offset("utc+05:30").unwrap(), 330);
        assert_eq!(resolve_timezone_offset("UTC-3").unwrap(), -180);
        assert_eq!(resolve_timezone_offset("+02:15").unwrap(), 135);
        assert!(resolve_timezone_offset("Mars/Base").is_err());
    }

    #[test]
    fn game_day_respects_boundary_hour() {
        let clock = GameClock::new(300, 4).unwrap();
        // 2026-01-05 01:30 по Екатеринбургу (UTC 2026-01-04 20:30) → игровой день 4 января.
        let late = dt("2026-01-04T20:30:00Z");
        assert_eq!(
            clock.game_day(late),
            NaiveDate::from_ymd_opt(2026, 1, 4).unwrap()
        );
        // 2026-01-05 05:00 по Екатеринбургу (UTC 00:00) → игровой день 5 января.
        let morning = dt("2026-01-05T00:00:00Z");
        assert_eq!(
            clock.game_day(morning),
            NaiveDate::from_ymd_opt(2026, 1, 5).unwrap()
        );
    }

    #[test]
    fn day_bounds_are_contiguous() {
        let clock = GameClock::new(300, 4).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
        let (start, end) = clock.day_bounds_utc(day).unwrap();
        assert_eq!(start, dt("2026-03-09T23:00:00Z"));
        assert_eq!(end, dt("2026-03-10T23:00:00Z"));
        let (next_start, _) = clock
            .day_bounds_utc(NaiveDate::from_ymd_opt(2026, 3, 11).unwrap())
            .unwrap();
        assert_eq!(end, next_start);
    }

    #[test]
    fn config_set_tz_updates_offset() {
        let mut cfg = Config::default();
        cfg.set_key("tz", "Europe/Moscow").unwrap();
        assert_eq!(cfg.utc_offset_minutes, 180);
        cfg.set_key("day_boundary_hour", "6").unwrap();
        assert_eq!(cfg.day_boundary_hour, 6);
        assert!(cfg.set_key("day_boundary_hour", "25").is_err());
        assert!(cfg.set_key("unknown_key", "1").is_err());
    }

    #[test]
    fn config_roundtrip_pairs() {
        let mut cfg = Config::default();
        cfg.set_key("daily_dm_target", "300").unwrap();
        for (key, value) in cfg.to_pairs() {
            assert_eq!(cfg.get_key(key).unwrap(), value);
        }
    }

    #[test]
    fn cs_mode_parsing() {
        assert_eq!(CsMode::parse("DM PRO"), CsMode::DmPro);
        assert_eq!(CsMode::parse("hsdm"), CsMode::HsDm);
        assert_eq!(CsMode::parse("Pistol-DM"), CsMode::PistolDm);
        assert_eq!(CsMode::parse("Retake"), CsMode::Retake);
        assert_eq!(CsMode::parse("что-то новое"), CsMode::Unknown);
        assert!(CsMode::DmPro.counts_for_dm_target());
        assert!(!CsMode::Kz.counts_for_dm_target());
    }

    #[test]
    fn mistake_categories_parse_all() {
        for cat in MistakeCategory::ALL {
            assert_eq!(MistakeCategory::parse(cat.as_str()).unwrap(), cat);
        }
        assert!(MistakeCategory::parse("nonsense").is_err());
    }

    #[test]
    fn timestamps_parse_variants() {
        assert_eq!(
            parse_timestamp("2026-01-05T10:00:00Z").unwrap(),
            dt("2026-01-05 10:00:00")
        );
        assert_eq!(
            parse_timestamp("2026-01-05").unwrap(),
            dt("2026-01-05T00:00:00Z")
        );
        assert_eq!(parse_timestamp("1767607200").unwrap().timestamp(), 1_767_607_200);
        assert!(parse_timestamp("не время").is_err());
    }

    #[test]
    fn challenge_day_index_and_target() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let ch = Challenge::default_from(start);
        assert_eq!(ch.daily_target(), 250);
        assert_eq!(ch.day_index(start), Some(1));
        assert_eq!(ch.day_index(ch.end_day()), Some(30));
        assert_eq!(ch.day_index(NaiveDate::from_ymd_opt(2026, 2, 1).unwrap()), None);
        assert_eq!(
            ch.end_day(),
            NaiveDate::from_ymd_opt(2026, 1, 30).unwrap()
        );
    }

    #[test]
    fn edpi_is_rounded() {
        assert_eq!(compute_edpi(800, 1.234), 987.2);
        assert_eq!(compute_edpi(400, 2.0), 800.0);
    }

    #[test]
    fn json_helpers_are_tolerant() {
        assert_eq!(json_i64(&serde_json::json!("62%")), Some(62));
        assert_eq!(json_u32(Some(&serde_json::json!("7")), 0), 7);
        assert_eq!(json_u32(None, 5), 5);
        assert!(json_bool(&serde_json::json!("да")).unwrap());
        assert_eq!(json_f64(&serde_json::json!("1,5")), Some(1.5));
    }

    #[test]
    fn faceit_match_validation_rejects_outliers() {
        let mut m = FaceitMatch {
            match_id: "1-test".to_string(),
            started_at: dt("2026-01-05T10:00:00Z"),
            finished_at: dt("2026-01-05T10:45:00Z"),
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
        };
        assert!(m.validate().is_ok());
        assert_eq!(m.net_seconds(), 2700);
        m.finished_at = dt("2026-01-05T10:01:00Z");
        assert!(m.validate().is_err());
    }
}
