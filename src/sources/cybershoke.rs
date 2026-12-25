//! Коннектор и парсер профиля CYBERSHOKE.
//!
//! Два режима, оба без платных API:
//! 1. **живой запрос** публичной страницы профиля (`sync cybershoke`);
//! 2. **офлайн-разбор** сохранённого снимка — JSON-выгрузки или HTML-страницы
//!    (`import cybershoke <файл>`), чтобы приложение работало без сети и не
//!    зависело от изменений вёрстки.
//!
//! Разбор намеренно «мягкий»: поля ищутся по набору синонимов (включая русские
//! подписи таблиц), а любые неподходящие записи отбрасываются с подсчётом,
//! вместо паники. Если не нашлось ни одной активности — возвращается понятная
//! ошибка с подсказкой про офлайн-импорт.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use scraper::{Html, ElementRef, Selector};
use serde_json::{Map, Value};

use crate::error::{AppError, AppResult, SourceKind};
use crate::models::{
    json_i64, json_str, json_timestamp, json_u32, pick, CsActivity, CsMode, Config,
};

use super::http::{self, HttpPolicy};

/// Источник для сообщений об ошибках.
pub const SOURCE_KIND: SourceKind = SourceKind::Cybershoke;

/// Базовый адрес сайта.
pub const BASE_URL: &str = "https://cybershoke.net";

const START_KEYS: [&str; 10] = [
    "started_at",
    "start",
    "started",
    "date",
    "recorded_at",
    "time",
    "from",
    "date_start",
    "начало",
    "дата",
];
const END_KEYS: [&str; 9] = [
    "ended_at",
    "ended",
    "end",
    "finished_at",
    "finished",
    "to",
    "date_end",
    "конец",
    "окончание",
];
const MODE_KEYS: [&str; 6] = ["mode", "game_mode", "server_mode", "server_type", "type", "режим"];
const MAP_KEYS: [&str; 4] = ["map", "map_name", "level", "карта"];
const SERVER_KEYS: [&str; 4] = ["server", "server_name", "host", "сервер"];
const KILLS_KEYS: [&str; 5] = ["kills", "k", "kills_total", "total_kills", "убийства"];
const DEATHS_KEYS: [&str; 5] = ["deaths", "d", "deaths_total", "total_deaths", "смерти"];
const ASSISTS_KEYS: [&str; 3] = ["assists", "a", "ассисты"];
const HS_KEYS: [&str; 6] = [
    "headshots",
    "hs",
    "hs_count",
    "headshot_kills",
    "hs_kills",
    "хедшоты",
];
const DAMAGE_KEYS: [&str; 4] = ["damage", "dmg", "total_damage", "урон"];
const WEAPON_KEYS: [&str; 5] = [
    "weapon_kills",
    "weapons",
    "kills_by_weapon",
    "weapon_stats",
    "оружие",
];
const DURATION_MIN_KEYS: [&str; 4] = [
    "duration_minutes",
    "duration_min",
    "minutes",
    "длительность_мин",
];
const DURATION_SEC_KEYS: [&str; 3] = ["duration_seconds", "duration_sec", "seconds"];

/// Ссылка на профиль CYBERSHOKE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsProfileRef {
    pub handle: String,
    pub url: String,
    pub steam_id: Option<String>,
}

impl CsProfileRef {
    pub fn label(&self) -> String {
        match &self.steam_id {
            Some(steam) => format!("{} ({steam})", self.handle),
            None => self.handle.clone(),
        }
    }
}

/// Разобранный снимок профиля.
#[derive(Debug, Clone, PartialEq)]
pub struct CsSnapshot {
    pub profile: CsProfileRef,
    pub fetched_at: DateTime<Utc>,
    pub activities: Vec<CsActivity>,
    /// `http` или `file`.
    pub source: String,
    /// `html` или `json`.
    pub format: String,
    /// Исходный текст снимка (сохраняется в БД целиком).
    pub raw: String,
}

impl CsSnapshot {
    pub fn total_kills(&self) -> u32 {
        self.activities.iter().map(|a| a.kills).sum()
    }

    pub fn dm_kills(&self) -> u32 {
        self.activities
            .iter()
            .filter(|a| a.mode.counts_for_dm_target())
            .map(|a| a.kills)
            .sum()
    }
}

/// Проверка SteamID64 (17 цифр, начинается с `7656`).
pub fn is_steam_id64(raw: &str) -> bool {
    let value = raw.trim();
    value.len() == 17 && value.starts_with("7656") && value.chars().all(|c| c.is_ascii_digit())
}

/// Разобрать пользовательский ввод (URL, никнейм, SteamID64) в ссылку на профиль.
pub fn resolve_profile(input: &str) -> AppResult<CsProfileRef> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(AppError::validation(
            "укажите ссылку на профиль CYBERSHOKE, никнейм или SteamID64",
        ));
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        let url = normalize_url(raw);
        let handle = handle_from_url(&url).ok_or_else(|| {
            AppError::validation(format!(
                "в ссылке `{raw}` не найден никнейм или SteamID64 профиля CYBERSHOKE"
            ))
        })?;
        let steam_id = if is_steam_id64(&handle) {
            Some(handle.clone())
        } else {
            query_param(&url, &["steamid", "steam_id", "steam"]).filter(|v| is_steam_id64(v))
        };
        return Ok(CsProfileRef {
            handle,
            url,
            steam_id,
        });
    }
    if raw.starts_with("cybershoke.net") || raw.starts_with("www.cybershoke.net") {
        return resolve_profile(&format!("https://{raw}"));
    }
    if is_steam_id64(raw) {
        return Ok(CsProfileRef {
            handle: raw.to_string(),
            url: format!("{BASE_URL}/user/{raw}", BASE_URL = BASE_URL),
            steam_id: Some(raw.to_string()),
        });
    }
    // Никнейм: разрешаем буквы/цифры/`_`/`-`/`.` и юникод (кириллица тоже встречается).
    if raw.chars().count() > 64 {
        return Err(AppError::validation("никнейм длиннее 64 символов"));
    }
    if !raw
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '|'))
    {
        return Err(AppError::validation(format!(
            "никнейм `{raw}` содержит недопустимые символы (разрешены буквы, цифры, `_`, `-`, `.`, `|`)"
        )));
    }
    Ok(CsProfileRef {
        handle: raw.to_string(),
        url: format!("{BASE_URL}/user/{raw}", BASE_URL = BASE_URL),
        steam_id: None,
    })
}

fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed.to_string()
}

fn split_path_and_query(url: &str) -> (&str, &str) {
    match url.split_once('?') {
        Some((path, query)) => (path, query),
        None => (url, ""),
    }
}

fn handle_from_url(url: &str) -> Option<String> {
    // Сначала смотрим query (например, `?steamid=7656...`).
    if let Some(value) = query_param(
        url,
        &["steamid", "steam_id", "user", "nickname", "nick", "player"],
    ) {
        if !value.trim().is_empty() {
            return Some(value.trim().to_string());
        }
    }
    let path = url.split('?').next().unwrap_or(url);
    let without_scheme = path
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let mut segments: Vec<&str> = without_scheme
        .split('/')
        .map(|segment| segment.trim())
        .filter(|segment| !segment.is_empty())
        .collect();
    // Первый сегмент — хост.
    if !segments.is_empty() && segments[0].contains('.') {
        segments.remove(0);
    }
    if segments.is_empty() {
        return None;
    }
    segments
        .iter()
        .rev()
        .find(|segment| !matches!(*segment, "profile" | "user" | "stats"))
        .map(|segment| (*segment).to_string())
}

fn query_param(url: &str, names: &[&str]) -> Option<String> {
    let (_, query) = split_path_and_query(url);
    if query.is_empty() {
        return None;
    }
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            let key_norm = crate::models::normalize_token(key);
            for name in names {
                if key_norm == crate::models::normalize_token(name) {
                    let decoded = value.replace("%20", " ").replace('+', " ");
                    if !decoded.trim().is_empty() {
                        return Some(decoded);
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Живой запрос
// ---------------------------------------------------------------------------

/// Скачать публичную страницу профиля и разобрать её.
pub fn fetch_snapshot(profile: &CsProfileRef, cfg: &Config) -> AppResult<CsSnapshot> {
    let policy = HttpPolicy::from_config(cfg);
    let html = http::fetch_text(
        &profile.url,
        SOURCE_KIND,
        &policy,
        "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8",
        None,
    )?;
    let mut snapshot = parse_html_snapshot(&html, Some(profile), http::now())?;
    snapshot.source = "http".to_string();
    snapshot.raw = html;
    Ok(snapshot)
}

// ---------------------------------------------------------------------------
// Офлайн-импорт
// ---------------------------------------------------------------------------

/// Загрузить снимок из файла: `.json` — JSON-выгрузка, `.html`/`.htm` — страница,
/// иначе формат определяется по содержимому.
pub fn load_snapshot(
    path: &Path,
    profile_hint: Option<&CsProfileRef>,
    default_mode: Option<CsMode>,
) -> AppResult<CsSnapshot> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| AppError::io(format!("чтение снимка {}", path.display()), err))?;
    let lower = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let looks_json = raw.trim_start().starts_with('{') || raw.trim_start().starts_with('[');
    let mut snapshot = match lower.as_str() {
        "json" => parse_json_snapshot(&raw, profile_hint, default_mode)?,
        "html" | "htm" => parse_html_snapshot(&raw, profile_hint, http::now())?,
        _ => {
            if looks_json {
                parse_json_snapshot(&raw, profile_hint, default_mode)?
            } else {
                parse_html_snapshot(&raw, profile_hint, http::now())?
            }
        }
    };
    snapshot.source = "file".to_string();
    snapshot.raw = raw;
    Ok(snapshot)
}

/// Разобрать JSON-снимок профиля CYBERSHOKE.
///
/// Поддерживаются три формы:
/// * массив активностей: `[{"started_at": ..., "kills": ...}, ...]`;
/// * объект с массивом в `activities` / `sessions` / `matches` / `data` / `items`;
/// * «полный» вид с метаданными профиля: `{"profile": {...}, "activities": [...]}`.
pub fn parse_json_snapshot(
    raw: &str,
    profile_hint: Option<&CsProfileRef>,
    default_mode: Option<CsMode>,
) -> AppResult<CsSnapshot> {
    let value: Value = serde_json::from_str(raw)?;
    let mut profile = profile_hint.cloned().unwrap_or(CsProfileRef {
        handle: "cybershoke".to_string(),
        url: BASE_URL.to_string(),
        steam_id: None,
    });
    if let Some(meta) = value.get("profile").and_then(|v| v.as_object()) {
        apply_profile_meta(&mut profile, meta);
    } else if let Some(meta) = value.as_object() {
        if let Some(inner) = meta.get("player").and_then(|v| v.as_object()) {
            apply_profile_meta(&mut profile, inner);
        }
    }
    let mut fetched_at = http::now();
    if let Some(meta) = value.as_object() {
        if let Some(raw_fetched) = pick(meta, &["fetched_at", "exported_at", "generated_at"]) {
            if let Ok(ts) = json_timestamp(raw_fetched) {
                fetched_at = ts;
            }
        }
    }
    let candidates = collect_activity_values(&value);
    if candidates.is_empty() {
        return Err(AppError::import(
            "в JSON не найдено ни одной активности CYBERSHOKE (ожидались объекты с полями времени и киллов)",
        ));
    }
    let mut activities = Vec::new();
    let mut rejected = 0usize;
    let mut last_error = String::new();
    for candidate in candidates {
        match activity_from_value(&candidate, default_mode) {
            Ok(activity) => activities.push(activity),
            Err(err) => {
                rejected += 1;
                last_error = err.to_string();
            }
        }
    }
    if activities.is_empty() {
        return Err(AppError::import(format!(
            "не удалось разобрать ни одной активности CYBERSHOKE (отклонено {rejected}). Последняя причина: {last_error}"
        )));
    }
    activities.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    Ok(CsSnapshot {
        profile,
        fetched_at,
        activities,
        source: "file".to_string(),
        format: "json".to_string(),
        raw: raw.to_string(),
    })
}

fn apply_profile_meta(profile: &mut CsProfileRef, meta: &Map<String, Value>) {
    if let Some(handle) = pick(meta, &["handle", "nickname", "nick", "name", "username", "ник"])
        .and_then(json_str)
    {
        profile.handle = handle;
    }
    if let Some(steam) = pick(meta, &["steam_id", "steamid", "steam_id64", "steam"])
        .and_then(json_str)
    {
        if is_steam_id64(&steam) {
            profile.steam_id = Some(steam);
        }
    }
    if let Some(url) = pick(meta, &["url", "profile_url", "link"]).and_then(json_str) {
        if url.starts_with("http") {
            profile.url = url;
        }
    }
}

/// Найти все «похожие на активность» объекты в произвольном JSON.
fn collect_activity_values(value: &Value) -> Vec<Value> {
    let mut result = Vec::new();
    match value {
        Value::Array(items) => {
            for item in items {
                if item.is_object() && looks_like_activity(item) {
                    result.push(item.clone());
                } else {
                    result.extend(collect_activity_values(item));
                }
            }
        }
        Value::Object(map) => {
            if looks_like_activity(value) && map.contains_key("kills") {
                result.push(value.clone());
                return result;
            }
            for (key, inner) in map.iter() {
                let key_norm = crate::models::normalize_token(key);
                let interesting = matches!(
                    key_norm.as_str(),
                    "activities"
                        | "sessions"
                        | "matches"
                        | "data"
                        | "items"
                        | "rows"
                        | "games"
                        | "history"
                        | "stats"
                        | "results"
                );
                if interesting || inner.is_array() {
                    result.extend(collect_activity_values(inner));
                }
            }
        }
        _ => {}
    }
    result
}

fn looks_like_activity(value: &Value) -> bool {
    let map = match value.as_object() {
        Some(map) => map,
        None => return false,
    };
    let has_time = pick(map, &START_KEYS).is_some();
    let has_kills = pick(map, &KILLS_KEYS).is_some();
    has_time && has_kills
}

/// Собрать `CsActivity` из произвольного объекта.
fn activity_from_value(value: &Value, default_mode: Option<CsMode>) -> AppResult<CsActivity> {
    let map = value
        .as_object()
        .ok_or_else(|| AppError::import("активность должна быть JSON-объектом"))?;
    let started_at = pick(map, &START_KEYS)
        .ok_or_else(|| AppError::import("в активности нет времени начала"))?
        .pipe_json_timestamp()?;
    let mut ended_at = match pick(map, &END_KEYS) {
        Some(raw) => raw.pipe_json_timestamp()?,
        None => started_at,
    };
    if ended_at == started_at {
        if let Some(minutes) = pick(map, &DURATION_MIN_KEYS).and_then(json_i64) {
            ended_at = started_at + Duration::minutes(minutes.max(0));
        } else if let Some(seconds) = pick(map, &DURATION_SEC_KEYS).and_then(json_i64) {
            ended_at = started_at + Duration::seconds(seconds.max(0));
        }
    }
    if ended_at < started_at {
        return Err(AppError::import(format!(
            "активность начинается позже, чем заканчивается ({started_at} > {ended_at})"
        )));
    }
    let mode = match pick(map, &MODE_KEYS).and_then(json_str) {
        Some(raw) => {
            let parsed = CsMode::parse(&raw);
            if parsed == CsMode::Unknown {
                default_mode.unwrap_or(CsMode::Unknown)
            } else {
                parsed
            }
        }
        None => default_mode.unwrap_or(CsMode::Unknown),
    };
    let kills = pick(map, &KILLS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    let deaths = pick(map, &DEATHS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0);
    if kills == 0 && deaths == 0 {
        return Err(AppError::import(
            "активность без киллов и смертей — вероятно, это не игровая сессия",
        ));
    }
    let mut weapon_kills = BTreeMap::new();
    if let Some(weapons) = pick(map, &WEAPON_KEYS) {
        collect_weapons(weapons, &mut weapon_kills);
    }
    // Плоские ключи вида `ak47_kills: 12`.
    for (key, inner) in map.iter() {
        let norm = crate::models::normalize_token(key);
        if let Some(weapon) = norm
            .strip_suffix("kills")
            .and_then(|prefix| weapon_code(prefix))
        {
            if let Some(count) = json_i64(inner) {
                let entry = weapon_kills.entry(weapon.to_string()).or_insert(0);
                *entry = entry.saturating_add(count.max(0) as u32);
            }
        }
    }
    Ok(CsActivity {
        started_at,
        ended_at,
        mode,
        map: pick(map, &MAP_KEYS).and_then(json_str).unwrap_or_default(),
        server: pick(map, &SERVER_KEYS).and_then(json_str).unwrap_or_default(),
        kills,
        deaths,
        assists: pick(map, &ASSISTS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0),
        headshots: pick(map, &HS_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0),
        damage: pick(map, &DAMAGE_KEYS).map(|v| json_u32(Some(v), 0)).unwrap_or(0),
        weapon_kills,
    })
}

/// Удобный метод-обёртка, чтобы читаемо парсить время из `&Value`.
trait JsonTimeExt {
    fn pipe_json_timestamp(&self) -> AppResult<DateTime<Utc>>;
}

impl JsonTimeExt for Value {
    fn pipe_json_timestamp(&self) -> AppResult<DateTime<Utc>> {
        json_timestamp(self)
    }
}

fn collect_weapons(value: &Value, out: &mut BTreeMap<String, u32>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter() {
                let code = weapon_code(key);
                match (code, inner) {
                    (Some(weapon), inner_value) => {
                        let count = json_i64(inner_value)
                            .or_else(|| {
                                inner_value
                                    .as_object()
                                    .and_then(|obj| pick(obj, &["kills", "count", "hits"]))
                                    .and_then(json_i64)
                            })
                            .unwrap_or(0);
                        let entry = out.entry(weapon.to_string()).or_insert(0);
                        *entry = entry.saturating_add(count.max(0) as u32);
                    }
                    (None, inner_value @ Value::Object(_)) => collect_weapons(inner_value, out),
                    _ => {}
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(obj) = item.as_object() {
                    let name = pick(obj, &["weapon", "name", "gun"]).and_then(json_str);
                    let count = pick(obj, &["kills", "count", "hits"])
                        .map(|v| json_u32(Some(v), 0))
                        .unwrap_or(0);
                    if let Some(name) = name {
                        if let Some(weapon) = weapon_code(&name) {
                            let entry = out.entry(weapon.to_string()).or_insert(0);
                            *entry = entry.saturating_add(count);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Канонический код оружия (совпадает с `metrics::WEAPON_LABELS`).
pub fn weapon_code(raw: &str) -> Option<&'static str> {
    let norm = crate::models::normalize_token(raw);
    let trimmed = norm.strip_prefix("data").unwrap_or(&norm).to_string();
    let value = trimmed.as_str();
    match value {
        "ak47" | "ak" | "ak47kills" => Some("ak47"),
        "m4a4" | "m4" => Some("m4a4"),
        "m4a1s" | "m4a1" | "m4a1silenced" => Some("m4a1_s"),
        "awp" => Some("awp"),
        "galil" | "galilar" | "galilkills" => Some("galil"),
        "deagle" | "deserteagle" | "desert" => Some("deagle"),
        "pistols" | "pistol" | "usp" | "usps" | "glock" | "glock18" | "p250" | "fiveseven"
        | "tec9" | "tec9kills" | "pistolkills" => Some("pistols"),
        "ssg08" | "scout" | "ssg" => Some("ssg08"),
        "sg553" | "krieg" => Some("sg553"),
        "aug" => Some("aug"),
        "famas" => Some("famas"),
        "mp9" | "mac10" | "ump45" | "p90" | "mp7" => Some("smg"),
        "knife" | "nож" => Some("knife"),
        "hegrenade" | "molotov" | "flashbang" | "smoke" | "grenade" => Some("grenade"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// HTML
// ---------------------------------------------------------------------------

fn selector(raw: &str) -> AppResult<Selector> {
    Selector::parse(raw).map_err(|err| AppError::parse("css-селектор", format!("{raw}: {err}")))
}

fn element_text(element: &ElementRef<'_>) -> String {
    element
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Разобрать HTML-страницу профиля.
///
/// Порядок попыток: встроенный JSON (`__NEXT_DATA__` и подобные) → карточки с
/// `data-*` атрибутами → таблицы со статистикой.
pub fn parse_html_snapshot(
    html: &str,
    profile_hint: Option<&CsProfileRef>,
    fetched_at: DateTime<Utc>,
) -> AppResult<CsSnapshot> {
    let document = Html::parse_document(html);
    let profile = profile_hint
        .cloned()
        .or_else(|| profile_from_html(&document))
        .unwrap_or(CsProfileRef {
            handle: "cybershoke".to_string(),
            url: BASE_URL.to_string(),
            steam_id: None,
        });

    let mut activities = activities_from_embedded_json(&document, None).unwrap_or_default();
    if activities.is_empty() {
        activities = activities_from_cards(&document).unwrap_or_default();
    }
    if activities.is_empty() {
        activities = activities_from_tables(&document).unwrap_or_default();
    }
    if activities.is_empty() {
        return Err(AppError::parse(
            "HTML профиля CYBERSHOKE",
            "не найдено ни таблиц со статистикой, ни data-атрибутов, ни встроенного JSON. \
             Сохраните страницу профиля и повторите импорт, либо пришлите JSON-выгрузку (см. ./samples)"
                .to_string(),
        ));
    }
    activities.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    Ok(CsSnapshot {
        profile,
        fetched_at,
        activities,
        source: "file".to_string(),
        format: "html".to_string(),
        raw: html.to_string(),
    })
}

fn profile_from_html(document: &Html) -> Option<CsProfileRef> {
    let link_selector = selector("a[href*='steamcommunity.com/profiles/']").ok()?;
    for link in document.select(&link_selector) {
        if let Some(href) = link.attr("href") {
            if let Some(steam) = href
                .split('/')
                .filter(|part| is_steam_id64(part))
                .next()
            {
                return Some(CsProfileRef {
                    handle: steam.to_string(),
                    url: format!("{BASE_URL}/user/{steam}", BASE_URL = BASE_URL),
                    steam_id: Some(steam.to_string()),
                });
            }
        }
    }
    None
}

fn activities_from_embedded_json(
    document: &Html,
    default_mode: Option<CsMode>,
) -> AppResult<Vec<CsActivity>> {
    let script_selector = selector("script")?;
    let mut activities = Vec::new();
    for script in document.select(&script_selector) {
        let script_type = script.attr("type").unwrap_or_default().to_ascii_lowercase();
        let is_json = script_type.contains("json") || script.attr("id") == Some("__NEXT_DATA__");
        if !is_json {
            continue;
        }
        let text = script.text().collect::<String>();
        let trimmed = text.trim();
        if trimmed.is_empty() || (!trimmed.starts_with('{') && !trimmed.starts_with('[')) {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            for candidate in collect_activity_values(&value) {
                if let Ok(activity) = activity_from_value(&candidate, default_mode) {
                    activities.push(activity);
                }
            }
        }
    }
    Ok(activities)
}

fn activities_from_cards(document: &Html) -> AppResult<Vec<CsActivity>> {
    let card_selector = selector("[data-mode][data-kills]")?;
    let mut activities = Vec::new();
    for card in document.select(&card_selector) {
        let mut map = Map::new();
        for attr_name in [
            "data-mode",
            "data-map",
            "data-server",
            "data-kills",
            "data-deaths",
            "data-assists",
            "data-headshots",
            "data-damage",
            "data-start",
            "data-ended",
            "data-end",
            "data-duration-minutes",
        ] {
            if let Some(value) = card.attr(attr_name) {
                let key = attr_name.trim_start_matches("data-").to_string();
                map.insert(key, Value::String(value.to_string()));
            }
        }
        if map.is_empty() {
            continue;
        }
        if let Ok(activity) = activity_from_value(&Value::Object(map), None) {
            activities.push(activity);
        }
    }
    Ok(activities)
}

fn activities_from_tables(document: &Html) -> AppResult<Vec<CsActivity>> {
    let table_selector = selector("table")?;
    let row_selector = selector("tr")?;
    let header_selector = selector("th")?;
    let cell_selector = selector("td")?;
    let mut activities = Vec::new();
    for table in document.select(&table_selector) {
        let headers: Vec<String> = table
            .select(&header_selector)
            .map(|cell| element_text(&cell))
            .collect();
        if headers.is_empty() {
            continue;
        }
        for row in table.select(&row_selector) {
            let cells: Vec<String> = row
                .select(&cell_selector)
                .map(|cell| element_text(&cell))
                .collect();
            if cells.len() != headers.len() {
                continue;
            }
            let mut map = Map::new();
            for (header, value) in headers.iter().zip(cells.iter()) {
                let key = crate::models::normalize_token(header);
                if key.is_empty() || value.trim().is_empty() {
                    continue;
                }
                map.insert(key, Value::String(value.clone()));
            }
            if map.is_empty() {
                continue;
            }
            if let Ok(activity) = activity_from_value(&Value::Object(map), None) {
                activities.push(activity);
            }
        }
    }
    Ok(activities)
}

// ---------------------------------------------------------------------------
// Сериализация снимка (для отчётов и повторного импорта)
// ---------------------------------------------------------------------------

/// Представление снимка в JSON-формате приложения `cs_grind_os`.
pub fn snapshot_to_json(snapshot: &CsSnapshot) -> AppResult<String> {
    let activities: Vec<Value> = snapshot
        .activities
        .iter()
        .map(|activity| {
            let weapon_kills: Map<String, Value> = activity
                .weapon_kills
                .iter()
                .map(|(weapon, count)| (weapon.clone(), Value::from(*count)))
                .collect();
            let mut object = Map::new();
            object.insert(
                "started_at".to_string(),
                Value::String(crate::models::fmt_ts(activity.started_at)),
            );
            object.insert(
                "ended_at".to_string(),
                Value::String(crate::models::fmt_ts(activity.ended_at)),
            );
            object.insert("mode".to_string(), Value::String(activity.mode.as_str().to_string()));
            object.insert("map".to_string(), Value::String(activity.map.clone()));
            object.insert("server".to_string(), Value::String(activity.server.clone()));
            object.insert("kills".to_string(), Value::from(activity.kills));
            object.insert("deaths".to_string(), Value::from(activity.deaths));
            object.insert("assists".to_string(), Value::from(activity.assists));
            object.insert("headshots".to_string(), Value::from(activity.headshots));
            object.insert("damage".to_string(), Value::from(activity.damage));
            object.insert("weapon_kills".to_string(), Value::Object(weapon_kills));
            Value::Object(object)
        })
        .collect();
    let mut root = Map::new();
    let mut profile_object = Map::new();
    profile_object.insert(
        "handle".to_string(),
        Value::String(snapshot.profile.handle.clone()),
    );
    profile_object.insert(
        "url".to_string(),
        Value::String(snapshot.profile.url.clone()),
    );
    profile_object.insert(
        "steam_id".to_string(),
        match &snapshot.profile.steam_id {
            Some(steam) => Value::String(steam.clone()),
            None => Value::Null,
        },
    );
    root.insert("profile".to_string(), Value::Object(profile_object));
    root.insert(
        "fetched_at".to_string(),
        Value::String(crate::models::fmt_ts(snapshot.fetched_at)),
    );
    root.insert(
        "source".to_string(),
        Value::String(snapshot.source.clone()),
    );
    root.insert("activities".to_string(), Value::Array(activities));
    Ok(serde_json::to_string_pretty(&Value::Object(root))?)
}

/// Проверить, что в снимке есть активности и вернуть их число.
pub fn snapshot_summary(snapshot: &CsSnapshot) -> String {
    format!(
        "активностей: {}, киллов: {}, DM-киллов: {}, режимы: {}",
        snapshot.activities.len(),
        snapshot.total_kills(),
        snapshot.dm_kills(),
        summarize_modes(&snapshot.activities)
    )
}

fn summarize_modes(activities: &[CsActivity]) -> String {
    let mut modes: BTreeMap<CsMode, usize> = BTreeMap::new();
    for activity in activities {
        *modes.entry(activity.mode).or_insert(0) += 1;
    }
    if modes.is_empty() {
        return "—".to_string();
    }
    modes
        .iter()
        .map(|(mode, count)| format!("{}×{count}", mode.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{parse_timestamp, fmt_day};

    #[test]
    fn resolves_nickname_url_and_steam_id() {
        let nick = resolve_profile("s1mple").unwrap();
        assert_eq!(nick.handle, "s1mple");
        assert_eq!(nick.url, "https://cybershoke.net/user/s1mple");
        assert!(nick.steam_id.is_none());

        let url = resolve_profile("https://cybershoke.net/user/12345/flusha").unwrap();
        assert_eq!(url.handle, "flusha");
        assert_eq!(url.url, "https://cybershoke.net/user/12345/flusha");

        let steam = resolve_profile("76561198000000001").unwrap();
        assert_eq!(steam.steam_id.as_deref(), Some("76561198000000001"));

        let from_query = resolve_profile("https://cybershoke.net/profile?steamid=76561198000000002").unwrap();
        assert_eq!(from_query.steam_id.as_deref(), Some("76561198000000002"));

        assert!(resolve_profile("").is_err());
        assert!(resolve_profile("ник с пробелами").is_err());
        assert!(resolve_profile("https://cybershoke.net/").is_err());
    }

    fn activity_json() -> Value {
        serde_json::json!({
            "started_at": "2026-01-05T10:00:00Z",
            "ended_at": "2026-01-05T10:22:00Z",
            "mode": "DM PRO",
            "map": "de_mirage",
            "server": "eu-3",
            "kills": 118,
            "deaths": 96,
            "assists": 7,
            "headshots": 61,
            "damage": 11800,
            "weapon_kills": {"ak-47": 40, "M4A1-S": 20, "deagle": 4}
        })
    }

    #[test]
    fn parses_array_snapshot_with_weapons() {
        let raw = serde_json::json!([activity_json()]).to_string();
        let snapshot = parse_json_snapshot(&raw, None, None).unwrap();
        assert_eq!(snapshot.activities.len(), 1);
        let activity = &snapshot.activities[0];
        assert_eq!(activity.mode, CsMode::DmPro);
        assert_eq!(activity.kills, 118);
        assert_eq!(activity.weapon_kills.get("ak47"), Some(&40));
        assert_eq!(activity.weapon_kills.get("m4a1_s"), Some(&20));
        assert_eq!(activity.weapon_kills.get("deagle"), Some(&4));
        assert_eq!(snapshot.format, "json");
    }

    #[test]
    fn parses_object_snapshot_with_meta_and_aliases() {
        let raw = serde_json::json!({
            "profile": {"nickname": "grinder", "steam_id": "76561198000000003"},
            "fetched_at": "2026-01-06T09:00:00Z",
            "sessions": [{
                "date": "2026-01-05 12:00:00",
                "duration_minutes": 15,
                "game_mode": "HSDM",
                "kills": "80",
                "deaths": "40",
                "hs": "75",
                "убийства": 80
            }]
        })
        .to_string();
        let snapshot = parse_json_snapshot(&raw, None, None).unwrap();
        assert_eq!(snapshot.profile.handle, "grinder");
        assert_eq!(snapshot.profile.steam_id.as_deref(), Some("76561198000000003"));
        assert_eq!(
            snapshot.fetched_at,
            parse_timestamp("2026-01-06T09:00:00Z").unwrap()
        );
        let activity = &snapshot.activities[0];
        assert_eq!(activity.mode, CsMode::HsDm);
        assert_eq!(activity.headshots, 75);
        assert_eq!(
            (activity.ended_at - activity.started_at).num_minutes(),
            15
        );
        assert_eq!(fmt_day(crate::models::GameClock::default().game_day(activity.started_at)), "2026-01-05");
    }

    #[test]
    fn default_mode_is_applied_when_missing() {
        let raw = serde_json::json!([{
            "started_at": "2026-01-05T10:00:00Z",
            "duration_minutes": 10,
            "kills": 50,
            "deaths": 20
        }])
        .to_string();
        let snapshot = parse_json_snapshot(&raw, None, Some(CsMode::Dm)).unwrap();
        assert_eq!(snapshot.activities[0].mode, CsMode::Dm);
        assert_eq!(snapshot.dm_kills(), 50);
    }

    #[test]
    fn empty_json_is_rejected_with_hint() {
        let err = parse_json_snapshot("{\"activities\": []}", None, None).unwrap_err();
        assert!(err.to_string().contains("ни одной активности"));
    }

    #[test]
    fn html_table_is_parsed() {
        let html = r#"
            <html><body>
            <table>
              <thead><tr><th>Дата</th><th>Режим</th><th>Карта</th><th>Убийства</th><th>Смерти</th><th>Хедшоты</th><th>Длительность мин</th></tr></thead>
              <tbody>
                <tr><td>2026-01-05 10:00:00</td><td>DM</td><td>de_dust2</td><td>70</td><td>40</td><td>30</td><td>12</td></tr>
                <tr><td>2026-01-05 10:20:00</td><td>DM</td><td>de_dust2</td><td>60</td><td>35</td><td>25</td><td>11</td></tr>
              </tbody>
            </table>
            </body></html>
        "#;
        let snapshot = parse_html_snapshot(html, None, http::now()).unwrap();
        assert_eq!(snapshot.activities.len(), 2);
        assert_eq!(snapshot.activities[0].kills, 70);
        assert_eq!(snapshot.dm_kills(), 130);
        assert_eq!(snapshot.format, "html");
    }

    #[test]
    fn html_cards_with_data_attributes_are_parsed() {
        let html = r#"
            <html><body>
              <div data-mode="KZ" data-map="kz_bhop" data-server="eu-1" data-kills="0" data-deaths="0"
                   data-start="2026-01-05T11:00:00Z" data-duration-minutes="20"></div>
              <div data-mode="AWP" data-map="de_nuke" data-kills="45" data-deaths="30"
                   data-start="2026-01-05T12:00:00Z" data-ended="2026-01-05T12:10:00Z"></div>
            </body></html>
        "#;
        let snapshot = parse_html_snapshot(html, None, http::now()).unwrap();
        assert_eq!(snapshot.activities.len(), 1);
        assert_eq!(snapshot.activities[0].mode, CsMode::Awp);
    }

    #[test]
    fn html_without_data_is_rejected() {
        let err = parse_html_snapshot("<html><body>нет данных</body></html>", None, http::now()).unwrap_err();
        assert!(err.to_string().contains("не найдено"));
    }

    #[test]
    fn snapshot_to_json_roundtrip() {
        let raw = serde_json::json!([activity_json()]).to_string();
        let snapshot = parse_json_snapshot(&raw, None, None).unwrap();
        let dumped = snapshot_to_json(&snapshot).unwrap();
        let again = parse_json_snapshot(&dumped, None, None).unwrap();
        assert_eq!(again.activities.len(), 1);
        assert_eq!(again.activities[0].kills, snapshot.activities[0].kills);
        assert_eq!(again.activities[0].weapon_kills, snapshot.activities[0].weapon_kills);
    }

    #[test]
    fn weapon_codes_are_canonical() {
        assert_eq!(weapon_code("AK-47"), Some("ak47"));
        assert_eq!(weapon_code("m4a1_s"), Some("m4a1_s"));
        assert_eq!(weapon_code("Desert Eagle"), Some("deagle"));
        assert_eq!(weapon_code("glock"), Some("pistols"));
        assert_eq!(weapon_code("что-то"), None);
    }

    #[test]
    fn steam_id_detection() {
        assert!(is_steam_id64("76561198000000001"));
        assert!(!is_steam_id64("7656119800000000"));
        assert!(!is_steam_id64("86561198000000001"));
        assert!(!is_steam_id64("nickname"));
    }
}
