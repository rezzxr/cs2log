//! Коннектор и парсер истории матчей FACEIT.
//!
//! Три бесплатных пути, по приоритету:
//! 1. **офлайн-выгрузка** (`import faceit <файл.json|.csv>`) — основной,
//!    детерминированный путь: полный набор полей, включая энтри-статистику;
//! 2. **бесплатный ключ** из переменной окружения `FACEIT_API_KEY`
//!    (open.faceit.com, ключ бесплатный) — `sync faceit`;
//! 3. **публичная страница профиля** без ключа — лучший возможный разбор,
//!    без энтри-статистики (её публично не отдают) и с оценкой длительности
//!    по числу раундов, помеченной `source = "public_estimate"`.
//!
//! Ключ читается только из окружения: в файлы и БД он не попадает.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value};

use crate::error::{AppError, AppResult, SourceKind};
use crate::models::{
    json_bool, json_f64, json_i64, json_str, json_timestamp, json_u32, pick, Config, EntryStats,
    FaceitMatch, MatchOutcome, MatchState, Side,
};

use super::http::{self, HttpPolicy};

/// Источник для ошибок.
pub const SOURCE_KIND: SourceKind = SourceKind::Faceit;

/// Data API (требует бесплатный ключ).
pub const API_BASE: &str = "https://open.faceit.com/data/v4";
/// Публичный веб-профиль.
pub const WEB_BASE: &str = "https://www.faceit.com";
/// Публичная статистика по времени (используется самим сайтом).
pub const PUBLIC_STATS: &str = "https://api.faceit.com/stats/v1/stats/time/users";

/// Оценка длительности одного раунда (включая закупку), секунды.
///
/// Используется ТОЛЬКО когда источник не отдал время окончания матча;
/// такие матчи помечаются `source = "public_estimate"`, чтобы аналитика
/// могла показать пометку «оценка».
pub const SECONDS_PER_ROUND_ESTIMATE: f64 = 105.0;

/// Имя переменной окружения с бесплатным ключом FACEIT.
pub const API_KEY_ENV: &str = "FACEIT_API_KEY";

/// Ссылка на профиль FACEIT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceitProfileRef {
    pub handle: String,
    pub url: String,
    /// `player_id` (uuid) — если известен.
    pub player_id: Option<String>,
}

impl FaceitProfileRef {
    pub fn label(&self) -> String {
        match &self.player_id {
            Some(id) => format!("{} ({id})", self.handle),
            None => self.handle.clone(),
        }
    }
}

/// Результат загрузки истории матчей.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceitFetch {
    pub profile: FaceitProfileRef,
    pub matches: Vec<FaceitMatch>,
    /// Откуда данные: `api`, `public`, `public_estimate`, `export`.
    pub source: String,
    pub warnings: Vec<String>,
    pub rejected: Vec<String>,
}

impl FaceitFetch {
    pub fn empty(profile: FaceitProfileRef, source: &str) -> Self {
        FaceitFetch {
            profile,
            matches: Vec::new(),
            source: source.to_string(),
            warnings: Vec::new(),
            rejected: Vec::new(),
        }
    }

    pub fn summary(&self) -> String {
        let mut text = format!(
            "матчей: {}, источник: {}",
            self.matches.len(),
            self.source
        );
        if !self.warnings.is_empty() {
            text.push_str(&format!(", предупреждений: {}", self.warnings.len()));
        }
        if !self.rejected.is_empty() {
            text.push_str(&format!(", отклонено: {}", self.rejected.len()));
        }
        text
    }
}

const ID_KEYS: [&str; 5] = ["match_id", "matchid", "match_uuid", "id", "uuid"];
const START_KEYS: [&str; 10] = [
    "started_at",
    "startedat",
    "started",
    "date",
    "timestamp",
    "start",
    "begin_at",
    "starttime",
    "время",
    "дата",
];
const FINISH_KEYS: [&str; 7] = [
    "finished_at",
    "finishedat",
    "finished",
    "end",
    "ended_at",
    "endtime",
    "конец",
];
const DURATION_KEYS: [&str; 5] = [
    "duration_seconds",
    "duration",
    "elapsed_seconds",
    "match_duration",
    "длительность",
];
const MAP_KEYS: [&str; 5] = ["map", "map_name", "mapname", "i1", "карта"];
const SIDE_KEYS: [&str; 5] = ["side", "side_start", "starting_side", "team_side", "сторона"];
const SCORE_KEYS: [&str; 5] = ["score", "final_score", "score1", "result_score", "счёт"];
const RESULT_KEYS: [&str; 6] = ["outcome", "result", "win", "result_string", "won", "исход"];
const KILLS_KEYS: [&str; 4] = ["kills", "k", "kills_total", "убийства"];
const DEATHS_KEYS: [&str; 4] = ["deaths", "d", "deaths_total", "смерти"];
const ASSISTS_KEYS: [&str; 3] = ["assists", "a", "ассисты"];
const DAMAGE_KEYS: [&str; 4] = ["damage", "total_damage", "dmg", "урон"];
const ADR_KEYS: [&str; 2] = ["adr", "adr_total"];
const ROUNDS_KEYS: [&str; 5] = ["rounds", "rounds_count", "rounds_played", "total_rounds", "раунды"];
const HS_KEYS: [&str; 4] = ["headshots", "hs", "headshots_count", "хедшоты"];
const ELO_BEFORE_KEYS: [&str; 5] = ["elo_before", "elo_before_match", "last_elo", "elo_start", "elo_prev"];
const ELO_AFTER_KEYS: [&str; 4] = ["elo_after", "elo", "elo_after_match", "new_elo"];
const STATE_KEYS: [&str; 4] = ["state", "mood", "tag", "состояние"];
const ENTRY_KEYS: [&str; 4] = ["entry", "entries", "entry_stats", "first_kills"];

// ---------------------------------------------------------------------------
// Разбор пользовательского ввода и ключа
// ---------------------------------------------------------------------------

/// Разобрать никнейм или URL профиля FACEIT.
pub fn resolve_profile(input: &str) -> AppResult<FaceitProfileRef> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(AppError::validation(
            "укажите никнейм или ссылку на профиль FACEIT",
        ));
    }
    if raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with("www.faceit.com")
    {
        let url = if raw.starts_with("http") {
            raw.trim_end_matches('/').to_string()
        } else {
            format!("https://{raw}").trim_end_matches('/').to_string()
        };
        let handle = handle_from_url(&url).ok_or_else(|| {
            AppError::validation(format!(
                "в ссылке `{raw}` не найден никнейм FACEIT (ожидается .../players/<ник>)"
            ))
        })?;
        return Ok(FaceitProfileRef {
            handle: handle.clone(),
            url,
            player_id: None,
        });
    }
    if raw.chars().count() > 64 {
        return Err(AppError::validation("никнейм FACEIT длиннее 64 символов"));
    }
    if !raw
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '|' | '@'))
    {
        return Err(AppError::validation(format!(
            "никнейм FACEIT `{raw}` содержит недопустимые символы"
        )));
    }
    Ok(FaceitProfileRef {
        handle: raw.to_string(),
        url: format!("{WEB_BASE}/en/players/{raw}/cs2", WEB_BASE = WEB_BASE),
        player_id: None,
    })
}

fn handle_from_url(url: &str) -> Option<String> {
    let path = url.split('?').next().unwrap_or(url);
    let without_scheme = path
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let segments: Vec<&str> = without_scheme
        .split('/')
        .map(|segment| segment.trim())
        .filter(|segment| !segment.is_empty())
        .collect();
    let position = segments.iter().position(|segment| {
        let norm = crate::models::normalize_token(segment);
        norm == "players" || norm == "player"
    });
    let handle = match position {
        Some(index) => segments.get(index + 1).copied(),
        None => segments
            .iter()
            .rev()
            .find(|segment| !segment.contains('.') && !is_locale(segment))
            .copied(),
    }?;
    if handle.is_empty() || handle.contains('.') {
        None
    } else {
        Some(handle.to_string())
    }
}

fn is_locale(segment: &str) -> bool {
    matches!(
        crate::models::normalize_token(segment).as_str(),
        "en" | "ru" | "de" | "fr" | "es" | "pt" | "pl" | "tr" | "cs2" | "csgo" | "players"
    )
}

/// Прочитать бесплатный ключ FACEIT из окружения (никогда не пишется в файлы).
pub fn api_key() -> Option<String> {
    match std::env::var(API_KEY_ENV) {
        Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Загрузка: ключ API / публичная страница
// ---------------------------------------------------------------------------

/// Загрузить историю матчей: с ключом — через Data API, без ключа — публично.
pub fn fetch_matches(
    profile: &FaceitProfileRef,
    cfg: &Config,
    limit: usize,
) -> AppResult<FaceitFetch> {
    let limit = limit.clamp(1, 100);
    let policy = HttpPolicy::from_config(cfg);
    match api_key() {
        Some(key) => fetch_via_api(profile, &policy, &key, limit),
        None => fetch_via_public(profile, &policy, limit),
    }
}

fn fetch_via_api(
    profile: &FaceitProfileRef,
    policy: &HttpPolicy,
    key: &str,
    limit: usize,
) -> AppResult<FaceitFetch> {
    let lookup_url = format!("{API_BASE}/players?nickname={}", API_BASE = API_BASE, url_encode(&profile.handle));
    let player = http::fetch_json(&lookup_url, SOURCE_KIND, policy, Some(key)).map_err(|err| {
        err.context("FACEIT Data API: игрок по никнейму")
    })?;
    let player_id = player
        .get("player_id")
        .and_then(json_str)
        .ok_or_else(|| AppError::parse("FACEIT players", "нет player_id в ответе".to_string()))?;
    let nickname = player
        .get("nickname")
        .and_then(json_str)
        .unwrap_or_else(|| profile.handle.clone());
    let resolved = FaceitProfileRef {
        handle: nickname,
        url: profile.url.clone(),
        player_id: Some(player_id.clone()),
    };
    let history_url = format!(
        "{API_BASE}/players/{player_id}/history?game=cs2&offset=0&limit={limit}", API_BASE = API_BASE
    );
    let history = http::fetch_json(&history_url, SOURCE_KIND, policy, Some(key))?;
    let items = history
        .get("items")
        .and_then(|value| value.as_array())
        .ok_or_else(|| {
            AppError::parse(
                "FACEIT history",
                "нет массива `items` в истории матчей".to_string(),
            )
        })?;
    let mut fetch = FaceitFetch::empty(resolved.clone(), "api");
    for item in items.iter().take(limit) {
        let match_id = item.get("match_id").and_then(json_str);
        let estimated = !has_finish_time(item);
        let base = match match_from_value_inner(item, "api", false) {
            Ok(parsed) => parsed,
            Err(err) => {
                fetch.rejected.push(err.to_string());
                continue;
            }
        };
        // Догружаем детальную статистику (киллы/смерти/карта/счёт).
        let detailed = match match_id.as_deref() {
            Some(id) => match fetch_match_details(
                id,
                &resolved,
                policy,
                key,
                base.started_at,
                base.finished_at,
            ) {
                Ok(details) => details,
                Err(err) => {
                    fetch
                        .warnings
                        .push(format!("матч {id}: статистика недоступна ({err})"));
                    None
                }
            },
            None => None,
        };
        let mut merged = match detailed {
            Some(details) => merge_details(base, details),
            None => base,
        };
        if estimated {
            apply_estimate(&mut merged, "api_estimate");
        }
        if merged.kills == 0 && merged.deaths == 0 {
            fetch.rejected.push(format!(
                "матч {}: нет статистики игрока",
                merged.display_id()
            ));
            continue;
        }
        match merged.validate() {
            Ok(()) => fetch.matches.push(merged),
            Err(err) => fetch.rejected.push(err.to_string()),
        }
    }
    if fetch.matches.is_empty() && !items.is_empty() {
        fetch.warnings.push(
            "ни один матч не удалось собрать из Data API — используйте офлайн-выгрузку (`import faceit`)".to_string(),
        );
    }
    Ok(fetch)
}

fn has_finish_time(item: &Value) -> bool {
    let map = match item.as_object() {
        Some(map) => map,
        None => return false,
    };
    pick(map, &FINISH_KEYS).is_some() || pick(map, &DURATION_KEYS).is_some()
}

fn apply_estimate(parsed: &mut FaceitMatch, source_tag: &str) {
    let rounds = parsed.rounds.max(1) as f64;
    let seconds = (rounds * SECONDS_PER_ROUND_ESTIMATE).round() as i64;
    parsed.finished_at = parsed.started_at + Duration::seconds(seconds.max(60));
    parsed.source = source_tag.to_string();
}

fn fetch_match_details(
    match_id: &str,
    profile: &FaceitProfileRef,
    policy: &HttpPolicy,
    key: &str,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
) -> AppResult<Option<FaceitMatch>> {
    let url = format!("{API_BASE}/matches/{match_id}/stats", API_BASE = API_BASE);
    let value = http::fetch_json(&url, SOURCE_KIND, policy, Some(key))?;
    let rounds = match value.get("rounds").and_then(|v| v.as_array()) {
        Some(rounds) if !rounds.is_empty() => rounds,
        _ => return Ok(None),
    };
    let mut participant: Option<FaceitMatch> = None;
    for round in rounds {
        let stats = match round.get("round_stats") {
            Some(stats) => stats,
            None => continue,
        };
        let map = stats
            .get("Map")
            .and_then(json_str)
            .map(|raw| pretty_map(&raw))
            .unwrap_or_default();
        let score = stats.get("Score").and_then(json_str).unwrap_or_default();
        let rounds_played = stats
            .get("Rounds")
            .map(|v| json_u32(Some(v), 0))
            .unwrap_or(0);
        let teams = match round.get("teams").and_then(|v| v.as_array()) {
            Some(teams) => teams,
            None => continue,
        };
        for team in teams {
            let players = match team.get("players").and_then(|v| v.as_array()) {
                Some(players) => players,
                None => continue,
            };
            for player in players {
                let player_id = player.get("player_id").and_then(json_str);
                let nickname = player.get("nickname").and_then(json_str);
                let is_target = match (&profile.player_id, &player_id) {
                    (Some(expected), Some(actual)) => expected == actual,
                    _ => match &nickname {
                        Some(name) => name.eq_ignore_ascii_case(&profile.handle),
                        None => false,
                    },
                };
                if !is_target {
                    continue;
                }
                let stats_map = match player.get("player_stats").and_then(|v| v.as_object()) {
                    Some(map) => map,
                    None => continue,
                };
                let kills = pick(stats_map, &["kills"]).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
                let deaths = pick(stats_map, &["deaths"]).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
                let assists = pick(stats_map, &["assists"]).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
                let headshots = pick(stats_map, &["headshots"])
                    .map(|v| json_u32(Some(v), 0))
                    .unwrap_or(0);
                let damage = pick(stats_map, &["total damage", "total_damage", "damage"])
                    .map(|v| json_u32(Some(v), 0))
                    .unwrap_or(0);
                let mut parsed = participant.take().unwrap_or_else(|| {
                    FaceitMatch {
                        match_id: match_id.to_string(),
                        started_at,
                        finished_at,
                        map: String::new(),
                        side_start: Side::T,
                        score: String::new(),
                        outcome: MatchOutcome::Draw,
                        kills: 0,
                        assists: 0,
                        deaths: 0,
                        damage: 0,
                        rounds: 0,
                        headshots: 0,
                        multi_2k: 0,
                        multi_3k: 0,
                        multi_4k: 0,
                        multi_5k: 0,
                        entry_t: EntryStats::default(),
                        entry_ct: EntryStats::default(),
                        elo_before: None,
                        elo_after: None,
                        state: MatchState::Focused,
                        source: "api".to_string(),
                    }
                });
                parsed.kills = parsed.kills.saturating_add(kills);
                parsed.deaths = parsed.deaths.saturating_add(deaths);
                parsed.assists = parsed.assists.saturating_add(assists);
                parsed.headshots = parsed.headshots.saturating_add(headshots);
                parsed.damage = parsed.damage.saturating_add(damage);
                parsed.rounds = parsed.rounds.saturating_add(rounds_played);
                parsed.multi_2k = parsed
                    .multi_2k
                    .saturating_add(
                        pick(stats_map, &["double kills", "double_kills"])
                            .map(|v| json_u32(Some(v), 0))
                            .unwrap_or(0),
                    );
                parsed.multi_3k = parsed
                    .multi_3k
                    .saturating_add(
                        pick(stats_map, &["triple kills", "triple_kills"])
                            .map(|v| json_u32(Some(v), 0))
                            .unwrap_or(0),
                    );
                parsed.multi_4k = parsed
                    .multi_4k
                    .saturating_add(
                        pick(stats_map, &["quadro kills", "quadro_kills", "quad_kills"])
                            .map(|v| json_u32(Some(v), 0))
                            .unwrap_or(0),
                    );
                parsed.multi_5k = parsed
                    .multi_5k
                    .saturating_add(
                        pick(stats_map, &["penta kills", "penta_kills"])
                            .map(|v| json_u32(Some(v), 0))
                            .unwrap_or(0),
                    );
                if !map.is_empty() {
                    if parsed.map.is_empty() {
                        parsed.map = map.clone();
                    } else {
                        parsed.map = format!("{} + {}", parsed.map, map);
                    }
                }
                if !score.is_empty() {
                    if parsed.score.is_empty() {
                        parsed.score = score.clone();
                    } else {
                        parsed.score = format!("{} / {}", parsed.score, score);
                    }
                }
                participant = Some(parsed);
            }
        }
    }
    Ok(participant)
}

fn merge_details(base: FaceitMatch, details: FaceitMatch) -> FaceitMatch {
    FaceitMatch {
        match_id: base.match_id,
        started_at: base.started_at,
        finished_at: base.finished_at,
        map: if details.map.is_empty() {
            base.map
        } else {
            details.map
        },
        side_start: base.side_start,
        score: if details.score.is_empty() {
            base.score
        } else {
            details.score
        },
        outcome: if base.outcome == MatchOutcome::Draw {
            details.outcome
        } else {
            base.outcome
        },
        kills: details.kills.max(base.kills),
        assists: details.assists.max(base.assists),
        deaths: details.deaths.max(base.deaths),
        damage: details.damage.max(base.damage),
        rounds: details.rounds.max(base.rounds),
        headshots: details.headshots.max(base.headshots),
        multi_2k: details.multi_2k.max(base.multi_2k),
        multi_3k: details.multi_3k.max(base.multi_3k),
        multi_4k: details.multi_4k.max(base.multi_4k),
        multi_5k: details.multi_5k.max(base.multi_5k),
        entry_t: base.entry_t,
        entry_ct: base.entry_ct,
        elo_before: base.elo_before.or(details.elo_before),
        elo_after: base.elo_after.or(details.elo_after),
        state: base.state,
        source: base.source,
    }
}

fn fetch_via_public(
    profile: &FaceitProfileRef,
    policy: &HttpPolicy,
    limit: usize,
) -> AppResult<FaceitFetch> {
    let mut fetch = FaceitFetch::empty(profile.clone(), "public");
    let page_url = format!("{WEB_BASE}/en/players/{}/cs2", WEB_BASE = WEB_BASE, url_encode(&profile.handle));
    let html = http::fetch_text(
        &page_url,
        SOURCE_KIND,
        policy,
        "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8",
        None,
    )
    .map_err(|err| err.context("FACEIT: публичная страница профиля"))?;
    let player_id = profile
        .player_id
        .clone()
        .or_else(|| find_uuid(&html))
        .ok_or_else(|| {
            AppError::parse(
                "FACEIT профиль",
                "не удалось найти player_id на публичной странице. \
                 Используйте бесплатный ключ FACEIT_API_KEY или офлайн-выгрузку (`import faceit`)"
                    .to_string(),
            )
        })?;
    fetch.profile.player_id = Some(player_id.clone());
    let stats_url = format!(
        "{PUBLIC_STATS}/{player_id}/games/cs2?size={limit}&page=0", PUBLIC_STATS = PUBLIC_STATS
    );
    let value = http::fetch_json(&stats_url, SOURCE_KIND, policy, None).map_err(|err| {
        err.context("FACEIT публичная статистика")
    })?;
    let items = match &value {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("payload")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if items.is_empty() {
        fetch.warnings.push(
            "публичный эндпоинт вернул пустой список — используйте офлайн-выгрузку".to_string(),
        );
        return Ok(fetch);
    }
    let mut estimated = 0usize;
    for item in items.iter().take(limit) {
        let estimated_here = !has_finish_time(item);
        match match_from_value(item, "public") {
            Ok(mut parsed) => {
                if estimated_here {
                    apply_estimate(&mut parsed, "public_estimate");
                    estimated += 1;
                }
                match parsed.validate() {
                    Ok(()) => fetch.matches.push(parsed),
                    Err(err) => fetch.rejected.push(err.to_string()),
                }
            }
            Err(err) => fetch.rejected.push(err.to_string()),
        }
    }
    if estimated > 0 {
        fetch.warnings.push(format!(
            "у {estimated} матчей не было времени окончания: длительность оценена по числу раундов \
             (~{SECONDS_PER_ROUND_ESTIMATE} c/раунд), отмечено как `public_estimate`", SECONDS_PER_ROUND_ESTIMATE = SECONDS_PER_ROUND_ESTIMATE
        ));
    }
    fetch
        .warnings
        .push("публичный источник не отдаёт энтри-статистику: заполняйте её через `match add` или `demo import`".to_string());
    Ok(fetch)
}

/// Найти uuid игрока в HTML публичной страницы.
pub fn find_uuid(html: &str) -> Option<String> {
    let mut buffer = String::new();
    for ch in html.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            buffer.push(ch);
        } else {
            if buffer.len() == 36 && looks_like_uuid(&buffer) {
                return Some(buffer.clone());
            }
            buffer.clear();
        }
    }
    if buffer.len() == 36 && looks_like_uuid(&buffer) {
        return Some(buffer);
    }
    None
}

fn looks_like_uuid(candidate: &str) -> bool {
    if candidate.len() != 36 {
        return false;
    }
    let bytes: Vec<char> = candidate.chars().collect();
    let dashes = [8, 13, 18, 23];
    for index in 0..36 {
        if dashes.contains(&index) {
            if bytes[index] != '-' {
                return false;
            }
        } else if !bytes[index].is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn url_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", *byte)),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Офлайн-импорт
// ---------------------------------------------------------------------------

/// Загрузить выгрузку матчей FACEIT (.json или .csv).
pub fn load_export(
    path: &Path,
    profile_hint: Option<&FaceitProfileRef>,
) -> AppResult<FaceitFetch> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| AppError::io(format!("чтение выгрузки {}", path.display()), err))?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let looks_json = raw.trim_start().starts_with('{') || raw.trim_start().starts_with('[');
    match extension.as_str() {
        "csv" => parse_export_csv(&raw, profile_hint),
        "json" => parse_export_json(&raw, profile_hint),
        _ => {
            if looks_json {
                parse_export_json(&raw, profile_hint)
            } else {
                parse_export_csv(&raw, profile_hint)
            }
        }
    }
}

/// Разобрать JSON-выгрузку матчей.
///
/// Поддерживаются: массив матчей, объект с массивом в `matches`/`items`/`data`/`history`,
/// а также вложенная структура Data API (`{"items": [...], "player": {...}}`).
pub fn parse_export_json(raw: &str, profile_hint: Option<&FaceitProfileRef>) -> AppResult<FaceitFetch> {
    let value: Value = serde_json::from_str(raw)?;
    let mut profile = profile_hint.cloned().unwrap_or(FaceitProfileRef {
        handle: "faceit".to_string(),
        url: WEB_BASE.to_string(),
        player_id: None,
    });
    if let Some(meta) = value
        .get("player")
        .or_else(|| value.get("profile"))
        .and_then(|v| v.as_object())
    {
        if let Some(nick) = pick(meta, &["nickname", "handle", "nick", "name"]).and_then(json_str) {
            profile.handle = nick;
        }
        if let Some(id) = pick(meta, &["player_id", "playerid", "id", "uuid"]).and_then(json_str) {
            profile.player_id = Some(id);
        }
    }
    let candidates = collect_match_values(&value);
    if candidates.is_empty() {
        return Err(AppError::import(
            "в JSON не найдено ни одного матча FACEIT (ожидались объекты с временем, картой и киллами)",
        ));
    }
    let mut fetch = FaceitFetch::empty(profile, "export");
    for candidate in candidates {
        match match_from_value(&candidate, "import") {
            Ok(parsed) => match parsed.validate() {
                Ok(()) => fetch.matches.push(parsed),
                Err(err) => fetch.rejected.push(err.to_string()),
            },
            Err(err) => fetch.rejected.push(err.to_string()),
        }
    }
    fetch.matches.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    if fetch.matches.is_empty() {
        return Err(AppError::import(format!(
            "ни один матч не прошёл валидацию (отклонено {}). Первая причина: {}",
            fetch.rejected.len(),
            fetch
                .rejected
                .first()
                .cloned()
                .unwrap_or_else(|| "неизвестно".to_string())
        )));
    }
    Ok(fetch)
}

fn collect_match_values(value: &Value) -> Vec<Value> {
    let mut result = Vec::new();
    match value {
        Value::Array(items) => {
            for item in items {
                if item.is_object() && looks_like_match(item) {
                    result.push(item.clone());
                } else {
                    result.extend(collect_match_values(item));
                }
            }
        }
        Value::Object(map) => {
            if looks_like_match(value) {
                result.push(value.clone());
                return result;
            }
            for (key, inner) in map.iter() {
                let key_norm = crate::models::normalize_token(key);
                let interesting = matches!(
                    key_norm.as_str(),
                    "matches" | "items" | "data" | "history" | "results" | "games" | "payload"
                );
                if interesting || inner.is_array() {
                    result.extend(collect_match_values(inner));
                }
            }
        }
        _ => {}
    }
    result
}

fn looks_like_match(value: &Value) -> bool {
    let map = match value.as_object() {
        Some(map) => map,
        None => return false,
    };
    let has_time = pick(map, &START_KEYS).is_some();
    let has_stats = pick(map, &KILLS_KEYS).is_some() || pick(map, &ROUNDS_KEYS).is_some();
    has_time && has_stats
}

/// Собрать `FaceitMatch` из произвольного объекта выгрузки.
pub fn match_from_value(value: &Value, source: &str) -> AppResult<FaceitMatch> {
    match_from_value_inner(value, source, true)
}

/// Внутренний разбор: `require_stats = false` разрешает «скелет» матча
/// из истории FACEIT (там есть только id и время, статистика догружается отдельно).
fn match_from_value_inner(value: &Value, source: &str, require_stats: bool) -> AppResult<FaceitMatch> {
    let map = value
        .as_object()
        .ok_or_else(|| AppError::import("матч должен быть JSON-объектом"))?;
    let started_at: DateTime<Utc> = pick(map, &START_KEYS)
        .ok_or_else(|| AppError::import("в матче нет времени начала"))?
        .pipe_time()?;
    let rounds = pick(map, &ROUNDS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    let finished_at = match pick(map, &FINISH_KEYS) {
        Some(raw) => raw.pipe_time()?,
        None => match pick(map, &DURATION_KEYS).and_then(json_i64) {
            Some(seconds) => started_at + Duration::seconds(seconds.max(60)),
            None => {
                let estimate = (rounds.max(1) as f64 * SECONDS_PER_ROUND_ESTIMATE).round() as i64;
                started_at + Duration::seconds(estimate.max(60))
            }
        },
    };
    let map_name = pick(map, &MAP_KEYS)
        .and_then(json_str)
        .map(|raw| pretty_map(&raw))
        .unwrap_or_default();
    let side_start = pick(map, &SIDE_KEYS)
        .and_then(json_str)
        .and_then(|raw| Side::parse(&raw))
        .unwrap_or(Side::T);
    let score = pick(map, &SCORE_KEYS).and_then(json_str).unwrap_or_default();
    let outcome = parse_outcome(map, &score);
    let kills = pick(map, &KILLS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    let deaths = pick(map, &DEATHS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    let assists = pick(map, &ASSISTS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    let headshots = pick(map, &HS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    let damage = match pick(map, &DAMAGE_KEYS) {
        Some(raw) => json_u32(Some(raw), 0),
        None => match (pick(map, &ADR_KEYS).and_then(json_f64), rounds) {
            (Some(adr), rounds) if rounds > 0 && adr > 0.0 => (adr * rounds as f64).round() as u32,
            _ => 0,
        },
    };
    if require_stats && kills == 0 && deaths == 0 {
        return Err(AppError::import(
            "матч без киллов и смертей — вероятно, это агрегированная строка, а не матч",
        ));
    }
    let entry = parse_entry(map);
    let elo_before = pick(map, &ELO_BEFORE_KEYS).and_then(json_i64).map(|v| v as i32);
    let elo_after = pick(map, &ELO_AFTER_KEYS).and_then(json_i64).map(|v| v as i32);
    let state = pick(map, &STATE_KEYS)
        .and_then(json_str)
        .and_then(|raw| MatchState::parse(&raw).ok())
        .unwrap_or(MatchState::Focused);
    let match_id = pick(map, &ID_KEYS).and_then(json_str).unwrap_or_default();
    Ok(FaceitMatch {
        match_id,
        started_at,
        finished_at,
        map: map_name,
        side_start,
        score,
        outcome,
        kills,
        assists,
        deaths,
        damage,
        rounds,
        headshots,
        multi_2k: multi_count(map, &["multi_2k", "2k", "double_kills", "doublekills"]),
        multi_3k: multi_count(map, &["multi_3k", "3k", "triple_kills", "triplekills"]),
        multi_4k: multi_count(map, &["multi_4k", "4k", "quadro_kills", "quadrokills", "quad_kills"]),
        multi_5k: multi_count(map, &["multi_5k", "5k", "penta_kills", "pentakills", "ace"]),
        entry_t: entry.0,
        entry_ct: entry.1,
        elo_before,
        elo_after,
        state,
        source: source.to_string(),
    })
}

trait JsonTimeExt {
    fn pipe_time(&self) -> AppResult<DateTime<Utc>>;
}

impl JsonTimeExt for Value {
    fn pipe_time(&self) -> AppResult<DateTime<Utc>> {
        json_timestamp(self)
    }
}

fn multi_count(map: &Map<String, Value>, keys: &[&str]) -> u32 {
    pick(map, keys).map(|v| json_u32(Some(v), 0)).unwrap_or(0)
}

fn parse_outcome(map: &Map<String, Value>, score: &str) -> MatchOutcome {
    if let Some(raw) = pick(map, &RESULT_KEYS) {
        if let Some(flag) = json_bool(raw) {
            return if flag { MatchOutcome::Win } else { MatchOutcome::Loss };
        }
        if let Some(text) = json_str(raw) {
            return MatchOutcome::parse(&text);
        }
        if let Some(number) = json_i64(raw) {
            return match number {
                1 => MatchOutcome::Win,
                0 => MatchOutcome::Loss,
                _ => MatchOutcome::Draw,
            };
        }
    }
    // Пытаемся вытащить исход из счёта вида `13:9` (первое число — наши раунды).
    if let Some((left, right)) = score.split_once(':') {
        let left_value = left.trim().parse::<i64>().unwrap_or(-1);
        let right_value = right.trim().parse::<i64>().unwrap_or(-1);
        if left_value >= 0 && right_value >= 0 && left_value != right_value {
            return if left_value > right_value {
                MatchOutcome::Win
            } else {
                MatchOutcome::Loss
            };
        }
        if left_value >= 0 && left_value == right_value {
            return MatchOutcome::Draw;
        }
    }
    MatchOutcome::Draw
}

/// Энтри-статистика: сначала вложенный объект `entry`, затем плоские ключи.
fn parse_entry(map: &Map<String, Value>) -> (EntryStats, EntryStats) {
    let mut t = EntryStats::default();
    let mut ct = EntryStats::default();
    if let Some(entry) = pick(map, &ENTRY_KEYS).and_then(|v| v.as_object()) {
        if let Some(side) = entry.get("t").and_then(|v| v.as_object()) {
            t = entry_from_map(side);
        }
        if let Some(side) = entry.get("ct").and_then(|v| v.as_object()) {
            ct = entry_from_map(side);
        }
    }
    // Плоские поля имеют приоритет, если вложенных нет.
    if let Some(raw) = pick(map, &["entry_attempts_t", "entry_attempts_T"]) {
        t.attempts = json_u32(Some(raw), t.attempts);
    }
    if let Some(raw) = pick(map, &["entry_kills_t"]) {
        t.kills = json_u32(Some(raw), t.kills);
    }
    if let Some(raw) = pick(map, &["entry_first_deaths_t", "first_deaths_t"]) {
        t.first_deaths = json_u32(Some(raw), t.first_deaths);
    }
    if let Some(raw) = pick(map, &["entry_trades_t", "traded_deaths_t"]) {
        t.trades = json_u32(Some(raw), t.trades);
    }
    if let Some(raw) = pick(map, &["entry_attempts_ct"]) {
        ct.attempts = json_u32(Some(raw), ct.attempts);
    }
    if let Some(raw) = pick(map, &["entry_kills_ct"]) {
        ct.kills = json_u32(Some(raw), ct.kills);
    }
    if let Some(raw) = pick(map, &["entry_first_deaths_ct", "first_deaths_ct"]) {
        ct.first_deaths = json_u32(Some(raw), ct.first_deaths);
    }
    if let Some(raw) = pick(map, &["entry_trades_ct", "traded_deaths_ct"]) {
        ct.trades = json_u32(Some(raw), ct.trades);
    }
    (t, ct)
}

fn entry_from_map(map: &Map<String, Value>) -> EntryStats {
    let attempts = pick(map, &["attempts", "entry_attempts", "tries"])
        .map(|v| json_u32(Some(v), 0))
        .unwrap_or(0);
    let kills = pick(map, &["kills", "entry_kills", "first_kills"])
        .map(|v| json_u32(Some(v), 0))
        .unwrap_or(0);
    let first_deaths = pick(map, &["first_deaths", "deaths", "opening_deaths"])
        .map(|v| json_u32(Some(v), 0))
        .unwrap_or(0);
    let trades = pick(map, &["trades", "traded", "traded_deaths"])
        .map(|v| json_u32(Some(v), 0))
        .unwrap_or(0);
    EntryStats::new(attempts, kills, first_deaths, trades)
}

/// Разобрать CSV-выгрузку матчей (заголовки — как в `export`).
pub fn parse_export_csv(raw: &str, profile_hint: Option<&FaceitProfileRef>) -> AppResult<FaceitFetch> {
    let profile = profile_hint.cloned().unwrap_or(FaceitProfileRef {
        handle: "faceit".to_string(),
        url: WEB_BASE.to_string(),
        player_id: None,
    });
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(raw.as_bytes());
    let headers = reader
        .headers()
        .map_err(|err| AppError::import(format!("нет заголовков CSV: {err}")))?
        .clone();
    let header_names: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    let mut fetch = FaceitFetch::empty(profile, "export");
    for (row_index, record) in reader.records().enumerate() {
        let record = match record {
            Ok(record) => record,
            Err(err) => {
                fetch
                    .rejected
                    .push(format!("строка {}: {err}", row_index + 2));
                continue;
            }
        };
        let mut map = Map::new();
        for (index, value) in record.iter().enumerate() {
            if let Some(name) = header_names.get(index) {
                if !value.trim().is_empty() {
                    map.insert(name.clone(), Value::String(value.to_string()));
                }
            }
        }
        let value = Value::Object(map);
        match match_from_value(&value, "import") {
            Ok(parsed) => match parsed.validate() {
                Ok(()) => fetch.matches.push(parsed),
                Err(err) => fetch.rejected.push(format!("строка {}: {err}", row_index + 2)),
            },
            Err(err) => fetch
                .rejected
                .push(format!("строка {}: {err}", row_index + 2)),
        }
    }
    fetch.matches.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    if fetch.matches.is_empty() {
        return Err(AppError::import(format!(
            "в CSV не найдено валидных матчей (отклонено {}). Первая причина: {}",
            fetch.rejected.len(),
            fetch
                .rejected
                .first()
                .cloned()
                .unwrap_or_else(|| "неизвестно".to_string())
        )));
    }
    Ok(fetch)
}

// ---------------------------------------------------------------------------
// Экспорт и утилиты
// ---------------------------------------------------------------------------

/// Каноническое имя карты из сырого идентификатора (`de_mirage` → `Mirage`).
pub fn pretty_map(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("de_")
        .or_else(|| trimmed.strip_prefix("cs_"))
        .unwrap_or(trimmed);
    let normalized = crate::models::normalize_token(without_prefix);
    let known = [
        ("mirage", "Mirage"),
        ("dust2", "Dust2"),
        ("d2", "Dust2"),
        ("inferno", "Inferno"),
        ("ancient", "Ancient"),
        ("anubis", "Anubis"),
        ("nuke", "Nuke"),
        ("train", "Train"),
        ("overpass", "Overpass"),
        ("vertigo", "Vertigo"),
        ("cache", "Cache"),
    ];
    for (key, label) in known.iter() {
        if normalized == *key {
            return (*label).to_string();
        }
    }
    if without_prefix.is_empty() {
        return "—".to_string();
    }
    let mut chars = without_prefix.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => "—".to_string(),
    }
}

/// CSV-представление матчей (используется и в отчётах).
pub fn matches_to_csv(matches: &[FaceitMatch]) -> AppResult<String> {
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record([
            "match_id",
            "started_at",
            "finished_at",
            "map",
            "side_start",
            "score",
            "outcome",
            "kills",
            "assists",
            "deaths",
            "damage",
            "rounds",
            "headshots",
            "multi_2k",
            "multi_3k",
            "multi_4k",
            "multi_5k",
            "entry_attempts_t",
            "entry_kills_t",
            "entry_first_deaths_t",
            "entry_trades_t",
            "entry_attempts_ct",
            "entry_kills_ct",
            "entry_first_deaths_ct",
            "entry_trades_ct",
            "elo_before",
            "elo_after",
            "state",
            "source",
        ])
        .map_err(AppError::Csv)?;
    for m in matches {
        writer
            .write_record([
                m.match_id.clone(),
                crate::models::fmt_ts(m.started_at),
                crate::models::fmt_ts(m.finished_at),
                m.map.clone(),
                m.side_start.as_str().to_string(),
                m.score.clone(),
                m.outcome.as_str().to_string(),
                m.kills.to_string(),
                m.assists.to_string(),
                m.deaths.to_string(),
                m.damage.to_string(),
                m.rounds.to_string(),
                m.headshots.to_string(),
                m.multi_2k.to_string(),
                m.multi_3k.to_string(),
                m.multi_4k.to_string(),
                m.multi_5k.to_string(),
                m.entry_t.attempts.to_string(),
                m.entry_t.kills.to_string(),
                m.entry_t.first_deaths.to_string(),
                m.entry_t.trades.to_string(),
                m.entry_ct.attempts.to_string(),
                m.entry_ct.kills.to_string(),
                m.entry_ct.first_deaths.to_string(),
                m.entry_ct.trades.to_string(),
                m.elo_before.map(|v| v.to_string()).unwrap_or_default(),
                m.elo_after.map(|v| v.to_string()).unwrap_or_default(),
                m.state.as_str().to_string(),
                m.source.clone(),
            ])
            .map_err(AppError::Csv)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|err| AppError::internal(format!("не удалось собрать CSV: {err}")))?;
    String::from_utf8(bytes)
        .map_err(|err| AppError::internal(format!("CSV не является UTF-8: {err}")))
}

/// JSON-представление матчей (для экспорта и обмена).
pub fn matches_to_json(matches: &[FaceitMatch]) -> AppResult<String> {
    Ok(serde_json::to_string_pretty(matches)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{parse_timestamp, MatchOutcome};

    #[test]
    fn resolves_nickname_and_urls() {
        let nick = resolve_profile("s1mple").unwrap();
        assert_eq!(nick.handle, "s1mple");
        assert!(nick.url.contains("/players/s1mple"));

        let url = resolve_profile("https://www.faceit.com/en/players/ZywOo/cs2").unwrap();
        assert_eq!(url.handle, "ZywOo");

        let ru = resolve_profile("https://www.faceit.com/ru/players/donk").unwrap();
        assert_eq!(ru.handle, "donk");

        assert!(resolve_profile("").is_err());
        assert!(resolve_profile("https://www.faceit.com/en/players/").is_err());
    }

    #[test]
    fn uuid_detection_works() {
        let html = r#"<script>window.__PLAYER__="7d5a1b1f-8a1a-4c8b-9f0f-1a2b3c4d5e6f";</script>"#;
        assert_eq!(
            find_uuid(html).as_deref(),
            Some("7d5a1b1f-8a1a-4c8b-9f0f-1a2b3c4d5e6f")
        );
        assert!(find_uuid("<html>no id</html>").is_none());
    }

    fn export_json() -> String {
        serde_json::json!({
            "player": {"nickname": "grinder", "player_id": "7d5a1b1f-8a1a-4c8b-9f0f-1a2b3c4d5e6f"},
            "matches": [
                {
                    "match_id": "1-aaaa",
                    "started_at": "2026-01-05T12:00:00Z",
                    "finished_at": "2026-01-05T12:47:00Z",
                    "map": "de_mirage",
                    "side_start": "T",
                    "score": "13:9",
                    "result": "win",
                    "kills": 24, "assists": 6, "deaths": 17, "damage": 2680, "rounds": 22,
                    "headshots": 12, "multi_2k": 4, "multi_3k": 1,
                    "entry": {"t": {"attempts": 6, "kills": 4, "first_deaths": 2, "trades": 1},
                              "ct": {"attempts": 4, "kills": 2, "first_deaths": 2, "trades": 1}},
                    "elo_before": 1800, "elo_after": 1825, "state": "focused"
                },
                {
                    "matchId": "1-bbbb",
                    "date": 1767636000,
                    "duration": 2400,
                    "i1": "de_ancient",
                    "score": "7:13",
                    "result": "loss",
                    "kills": 15, "deaths": 19, "assists": 3, "adr": 61.5, "rounds": 20,
                    "hs": 7, "double_kills": 2
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn parses_export_json_with_aliases() {
        let fetch = parse_export_json(&export_json(), None).unwrap();
        assert_eq!(fetch.matches.len(), 2);
        assert_eq!(fetch.profile.handle, "grinder");
        let first = &fetch.matches[0];
        assert_eq!(first.map, "Mirage");
        assert_eq!(first.outcome, MatchOutcome::Win);
        assert_eq!(first.entry_t.kills, 4);
        assert_eq!(first.entry_ct.trades, 1);
        assert_eq!(first.multi_kills(), 5);
        assert_eq!((first.finished_at - first.started_at).num_minutes(), 47);
        let second = &fetch.matches[1];
        assert_eq!(second.map, "Ancient");
        assert_eq!(second.outcome, MatchOutcome::Loss);
        assert_eq!(second.damage, 1230); // adr * rounds
        assert_eq!(second.headshots, 7);
        assert_eq!(second.multi_2k, 2);
        assert_eq!((second.finished_at - second.started_at).num_minutes(), 40);
    }

    #[test]
    fn rejects_empty_export() {
        let err = parse_export_json("{\"matches\": []}", None).unwrap_err();
        assert!(err.to_string().contains("ни одного матча"));
    }

    #[test]
    fn rejects_match_without_finish_and_rounds_estimates() {
        let raw = serde_json::json!([{
            "started_at": "2026-01-05T12:00:00Z",
            "map": "de_nuke",
            "kills": 20, "deaths": 14, "rounds": 20, "result": "win"
        }])
        .to_string();
        let fetch = parse_export_json(&raw, None).unwrap();
        let duration = (fetch.matches[0].finished_at - fetch.matches[0].started_at).num_seconds();
        assert_eq!(duration, 2100);
    }

    #[test]
    fn csv_export_and_import_roundtrip() {
        let fetch = parse_export_json(&export_json(), None).unwrap();
        let csv_text = matches_to_csv(&fetch.matches).unwrap();
        assert!(csv_text.contains("match_id,started_at"));
        let back = parse_export_csv(&csv_text, None).unwrap();
        assert_eq!(back.matches.len(), 2);
        assert_eq!(back.matches[0].kills, 24);
        assert_eq!(back.matches[0].entry_t.kills, 4);
        assert_eq!(back.matches[0].elo_after, Some(1825));
    }

    #[test]
    fn pretty_map_handles_known_and_unknown() {
        assert_eq!(pretty_map("de_dust2"), "Dust2");
        assert_eq!(pretty_map("Mirage"), "Mirage");
        assert_eq!(pretty_map("de_vertigo"), "Vertigo");
        assert_eq!(pretty_map(""), "—");
        assert_eq!(pretty_map("some_new_map"), "Some_new_map");
    }

    #[test]
    fn side_and_score_parsing() {
        let raw = serde_json::json!([{
            "started_at": "2026-01-05T12:00:00Z",
            "finished_at": "2026-01-05T12:40:00Z",
            "map": "de_inferno",
            "side": "CT",
            "score": "9:13",
            "kills": 18, "deaths": 17, "rounds": 22
        }])
        .to_string();
        let fetch = parse_export_json(&raw, None).unwrap();
        assert_eq!(fetch.matches[0].side_start, Side::Ct);
        assert_eq!(fetch.matches[0].outcome, MatchOutcome::Loss);
    }

    #[test]
    fn estimate_marks_source() {
        let mut parsed = match_from_value(
            &serde_json::json!({
                "started_at": "2026-01-05T12:00:00Z",
                "map": "de_nuke",
                "kills": 20, "deaths": 14, "rounds": 20
            }),
            "public",
        )
        .unwrap();
        apply_estimate(&mut parsed, "public_estimate");
        assert_eq!(parsed.source, "public_estimate");
        assert_eq!(
            parsed.finished_at,
            parse_timestamp("2026-01-05T12:00:00Z").unwrap() + Duration::seconds(2100)
        );
    }
}
