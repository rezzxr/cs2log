//! Импорт локально разобранных демо-данных.
//!
//! Что делает модуль:
//! * валидирует схему JSON-выгрузки (раунд, тик, тип события, позиция, оружие, урон);
//! * считает детерминированный хэш содержимого и дедуплицирует импорт;
//! * привязывает события к тикам и генерирует консольные команды
//!   `demo_gototick <tick>` для первых 30 секунд проигранных раундов,
//!   где смерть не была разменяна;
//! * считает энтри-статистику T/CT по событиям (данные, которых нет в
//!   публичном FACEIT API);
//! * пишет всё в SQLite через [`crate::db::Db`].

use std::path::Path;

use chrono::{NaiveDate, Utc};
use serde_json::{Map, Value};

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::models::{
    json_bool, json_f64, json_i64, json_str, json_u32, pick, DemoEvent, DemoEventType, DemoFile,
    DemoRoundInfo, EntryStats, Mistake, ReviewTick, Side, stable_hash_tagged,
};

/// Окно разбора «раннего» раунда по умолчанию, секунды.
pub const EARLY_ROUND_SECONDS: f64 = 30.0;
/// Сколько секунд после смерти считаем размен.
pub const TRADE_WINDOW_SECONDS: f64 = 5.0;
/// Ожидаемый `schema` в выгрузке (подсказка, не жёсткое требование).
pub const EXPECTED_SCHEMA: &str = "cs_grind_os.demo.v1";

/// Результат разбора файла.
#[derive(Debug, Clone)]
pub struct DemoParse {
    pub file: DemoFile,
    pub hash: String,
    pub warnings: Vec<String>,
    /// Путь к исходному файлу (для журнала).
    pub raw_path: String,
}

/// Дополнительная энтри-статистика, посчитанная по демо.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DemoEntryStats {
    pub t: EntryStats,
    pub ct: EntryStats,
    /// Раунды, где сторона игрока неизвестна.
    pub unknown: EntryStats,
}

impl DemoEntryStats {
    pub fn total(&self) -> EntryStats {
        let mut total = self.t;
        total.add(self.ct);
        total.add(self.unknown);
        total
    }

    pub fn summary(&self) -> String {
        let total = self.total();
        format!(
            "энтри: попыток {}, энтри-убийств {}, первых смертей {}, разменов {} (T {} / {}, CT {} / {})",
            total.attempts,
            total.kills,
            total.first_deaths,
            total.trades,
            self.t.kills,
            self.t.first_deaths,
            self.ct.kills,
            self.ct.first_deaths
        )
    }
}

/// Итог импорта в БД.
#[derive(Debug, Clone)]
pub struct DemoImportReport {
    pub demo_id: i64,
    pub match_ref: String,
    pub map: String,
    pub inserted_events: usize,
    pub duplicate: bool,
    pub review_ticks: Vec<ReviewTick>,
    pub entry: DemoEntryStats,
    pub warnings: Vec<String>,
}

impl DemoImportReport {
    pub fn summary(&self) -> String {
        format!(
            "демо #{}{}: {} событий, тиков для разбора: {}",
            self.demo_id,
            if self.duplicate {
                " (уже импортировано, пропущено)"
            } else {
                ""
            },
            self.inserted_events,
            self.review_ticks.len()
        )
    }
}

// ---------------------------------------------------------------------------
// Разбор файла
// ---------------------------------------------------------------------------

/// Прочитать и разобрать демо-JSON из файла.
pub fn parse_file(path: &Path, player_override: Option<&str>) -> AppResult<DemoParse> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| AppError::io(format!("чтение демо {}", path.display()), err))?;
    let mut parsed = parse_json(&raw, player_override)?;
    parsed.raw_path = path.to_string_lossy().to_string();
    Ok(parsed)
}

/// Разобрать демо-JSON из строки.
pub fn parse_json(raw: &str, player_override: Option<&str>) -> AppResult<DemoParse> {
    let value: Value = serde_json::from_str(raw)?;
    let object = value
        .as_object()
        .ok_or_else(|| AppError::import("демо-файл должен быть JSON-объектом"))?;
    let mut warnings = Vec::new();
    if let Some(schema) = object.get("schema").and_then(json_str) {
        if schema != EXPECTED_SCHEMA {
            warnings.push(format!(
                "неожиданная схема `{schema}` (ожидалась {EXPECTED_SCHEMA}) — пробуем разобрать всё равно", EXPECTED_SCHEMA = EXPECTED_SCHEMA
            ));
        }
    }
    let match_ref = pick(object, &["match_ref", "match", "match_id", "id"])
        .and_then(json_str)
        .unwrap_or_default();
    if match_ref.is_empty() {
        warnings.push("в демо нет match_ref — матч не связать с FACEIT автоматически".to_string());
    }
    let map = pick(object, &["map", "map_name", "level"])
        .and_then(json_str)
        .unwrap_or_default();
    let player = player_override
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| pick(object, &["player", "nickname", "demo_player", "target"]).and_then(json_str));
    let tick_rate = pick(object, &["tick_rate", "tickrate", "tick_rate_hz", "rate"])
        .and_then(json_i64)
        .map(|value| value.clamp(16, 256) as u32)
        .unwrap_or(64);

    let events_value = pick(object, &["events", "timeline", "deaths", "kills", "log"])
        .ok_or_else(|| {
            AppError::import(
                "в демо нет массива событий (`events`) — нечего разбирать по тикам",
            )
        })?;
    let events_array = events_value.as_array().ok_or_else(|| {
        AppError::import("поле `events` должно быть массивом объектов")
    })?;
    if events_array.is_empty() {
        return Err(AppError::import("массив событий пуст"));
    }
    let mut events = Vec::with_capacity(events_array.len());
    let mut rejected = Vec::new();
    for (index, item) in events_array.iter().enumerate() {
        match event_from_value(item) {
            Ok(event) => events.push(event),
            Err(err) => rejected.push(format!("событие #{}: {err}", index + 1)),
        }
    }
    if events.is_empty() {
        return Err(AppError::import(format!(
            "ни одно событие не прошло валидацию. Первая причина: {}",
            rejected
                .first()
                .cloned()
                .unwrap_or_else(|| "неизвестно".to_string())
        )));
    }
    if !rejected.is_empty() {
        warnings.push(format!(
            "отклонено событий: {} (первая причина: {})",
            rejected.len(),
            rejected.first().cloned().unwrap_or_default()
        ));
    }
    let mut rounds = Vec::new();
    if let Some(rounds_value) = pick(object, &["rounds", "round_info", "rounds_meta"]) {
        if let Some(items) = rounds_value.as_array() {
            for item in items {
                if let Some(round_info) = round_from_value(item) {
                    rounds.push(round_info);
                }
            }
        }
    }
    events.sort_by(|a, b| a.round.cmp(&b.round).then_with(|| a.tick.cmp(&b.tick)));
    let file = DemoFile {
        match_ref,
        map,
        player,
        tick_rate: Some(tick_rate),
        events,
        rounds,
    };
    let hash = demo_hash(&file);
    Ok(DemoParse {
        file,
        hash,
        warnings,
        raw_path: String::new(),
    })
}

fn event_from_value(value: &Value) -> AppResult<DemoEvent> {
    let map = value
        .as_object()
        .ok_or_else(|| AppError::import("событие должно быть объектом"))?;
    let round = pick(map, &["round", "round_number", "round_no", "rnd"])
        .and_then(json_i64)
        .ok_or_else(|| AppError::import("нет номера раунда"))?;
    if round < 1 {
        return Err(AppError::import("номер раунда должен быть ≥ 1"));
    }
    let tick = pick(map, &["tick", "game_tick", "t"])
        .and_then(json_i64)
        .ok_or_else(|| AppError::import("нет тика события"))?;
    if tick < 0 {
        return Err(AppError::import("тик не может быть отрицательным"));
    }
    let type_raw = pick(map, &["type", "event", "event_type", "kind"])
        .and_then(json_str)
        .unwrap_or_else(|| "kill".to_string());
    let event_type = DemoEventType::parse(&type_raw);
    if event_type == DemoEventType::Unknown {
        return Err(AppError::import(format!(
            "неизвестный тип события `{type_raw}`"
        )));
    }
    let attacker = pick(map, &["attacker", "killer", "player", "src"]).and_then(json_str);
    let victim = pick(map, &["victim", "target", "dead", "dst"]).and_then(json_str);
    if attacker.is_none() && victim.is_none() {
        return Err(AppError::import("событие без участников (attacker/victim)"));
    }
    let weapon = pick(map, &["weapon", "gun", "weapon_name"]).and_then(json_str);
    let damage = pick(map, &["damage", "dmg", "health_damage"]).map(|v| json_u32(Some(v), 0));
    let position = pick(map, &["position", "pos", "origin", "coordinates"]).and_then(position_from_value);
    let traded = pick(map, &["traded", "is_traded", "trade"]).and_then(json_bool).unwrap_or(false);
    let seconds_into_round = pick(map, &["seconds_into_round", "seconds", "time", "round_time"])
        .and_then(json_f64);
    Ok(DemoEvent {
        round: round as u32,
        tick,
        event_type,
        attacker,
        victim,
        weapon,
        damage,
        position,
        traded,
        seconds_into_round,
    })
}

fn position_from_value(value: &Value) -> Option<[f64; 3]> {
    match value {
        Value::Array(items) if items.len() >= 3 => {
            let x = json_f64(&items[0])?;
            let y = json_f64(&items[1])?;
            let z = json_f64(&items[2])?;
            Some([x, y, z])
        }
        Value::Object(map) => {
            let x = pick(map, &["x", "0"]).and_then(json_f64)?;
            let y = pick(map, &["y", "1"]).and_then(json_f64)?;
            let z = pick(map, &["z", "2"]).and_then(json_f64)?;
            Some([x, y, z])
        }
        Value::String(raw) => {
            let parts: Vec<f64> = raw
                .split(|c: char| c == ',' || c == ' ')
                .filter(|part| !part.trim().is_empty())
                .filter_map(|part| part.trim().parse::<f64>().ok())
                .collect();
            if parts.len() >= 3 {
                Some([parts[0], parts[1], parts[2]])
            } else {
                None
            }
        }
        _ => None,
    }
}

fn round_from_value(value: &Value) -> Option<DemoRoundInfo> {
    let map = value.as_object()?;
    let round = pick(map, &["round", "round_number", "round_no"])
        .and_then(json_i64)?
        .max(1) as u32;
    let winner = pick(map, &["winner", "winner_side", "winner_team"])
        .and_then(json_str)
        .and_then(|raw| Side::parse(&raw));
    let player_side = pick(map, &["player_side", "side", "our_side"])
        .and_then(json_str)
        .and_then(|raw| Side::parse(&raw));
    let reason = pick(map, &["reason", "end_reason", "win_reason"]).and_then(json_str);
    Some(DemoRoundInfo {
        round,
        winner,
        player_side,
        reason,
    })
}

/// Детерминированный хэш содержимого демо (не зависит от порядка ключей JSON).
pub fn demo_hash(file: &DemoFile) -> String {
    let mut canonical = String::new();
    canonical.push_str(&file.match_ref);
    canonical.push('|');
    canonical.push_str(&file.map);
    canonical.push('|');
    canonical.push_str(file.player.as_deref().unwrap_or(""));
    canonical.push('|');
    canonical.push_str(&file.tick_rate.unwrap_or(64).to_string());
    for event in &file.events {
        canonical.push_str(&format!(
            ";{}:{}:{}:{}:{}:{}:{}:{}",
            event.round,
            event.tick,
            event.event_type.as_str(),
            event.attacker.as_deref().unwrap_or(""),
            event.victim.as_deref().unwrap_or(""),
            event.weapon.as_deref().unwrap_or(""),
            event.damage.unwrap_or(0),
            if event.traded { 1 } else { 0 }
        ));
    }
    for round in &file.rounds {
        canonical.push_str(&format!(
            "|r{}:{:?}:{:?}",
            round.round,
            round.winner.map(|s| s.as_str()),
            round.player_side.map(|s| s.as_str())
        ));
    }
    stable_hash_tagged("demo", &canonical)
}

// ---------------------------------------------------------------------------
// Тики для разбора
// ---------------------------------------------------------------------------

/// Сгенерировать `demo_gototick <tick>` для ранних смертей без размена.
///
/// * `window_seconds` — окно «первых секунд» раунда (по умолчанию 30);
/// * `lost_only` — только проигранные раунды (если сторона игрока известна);
/// * `limit` — максимум строк.
pub fn review_ticks(
    file: &DemoFile,
    player: &str,
    window_seconds: f64,
    lost_only: bool,
    limit: usize,
) -> Vec<ReviewTick> {
    if player.trim().is_empty() {
        return Vec::new();
    }
    let tick_rate = file.tick_rate.unwrap_or(64).max(1);
    let mut result: Vec<ReviewTick> = Vec::new();
    let mut rounds: Vec<u32> = file.events.iter().map(|e| e.round).collect();
    rounds.sort_unstable();
    rounds.dedup();
    for round in rounds {
        let round_info = file.rounds.iter().find(|r| r.round == round);
        let death = file
            .events
            .iter()
            .filter(|event| event.round == round && is_player_death(event, player))
            .find(|event| event.seconds_from_tick(tick_rate) <= window_seconds);
        let death = match death {
            Some(event) => event,
            None => continue,
        };
        if is_traded(file, death, player, tick_rate) {
            continue;
        }
        if lost_only {
            if let Some(info) = round_info {
                if let (Some(winner), Some(side)) = (info.winner, info.player_side) {
                    if winner == side {
                        continue;
                    }
                }
            }
        }
        let seconds = death.seconds_from_tick(tick_rate);
        let weapon = death
            .weapon
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let killer = death.attacker.clone().unwrap_or_else(|| "неизвестно".to_string());
        let reason = format!(
            "раунд {round}: смерть на {seconds:.1} c от {killer} ({weapon}) без размена"
        );
        result.push(ReviewTick {
            round,
            tick: death.tick,
            command: format!("demo_gototick {}", death.tick),
            reason,
            seconds_into_round: seconds,
            weapon,
        });
    }
    result.sort_by(|a, b| a.round.cmp(&b.round).then_with(|| a.tick.cmp(&b.tick)));
    if limit > 0 && result.len() > limit {
        result.truncate(limit);
    }
    result
}

fn is_player_death(event: &DemoEvent, player: &str) -> bool {
    let victim_is_player = event
        .victim
        .as_deref()
        .map(|victim| victim.eq_ignore_ascii_case(player))
        .unwrap_or(false);
    match event.event_type {
        DemoEventType::Death | DemoEventType::Kill => victim_is_player,
        _ => false,
    }
}

/// Разменяна ли смерть игрока (явный флаг или убийство убийцы в течение 5 секунд).
pub fn is_traded(file: &DemoFile, death: &DemoEvent, player: &str, tick_rate: u32) -> bool {
    if death.traded {
        return true;
    }
    let killer = match death.attacker.as_deref() {
        Some(value) => value,
        None => return false,
    };
    let window_ticks = (TRADE_WINDOW_SECONDS * tick_rate as f64).round() as i64;
    file.events.iter().any(|event| {
        event.round == death.round
            && event.tick > death.tick
            && event.tick - death.tick <= window_ticks
            && event.event_type == DemoEventType::Kill
            && event
                .victim
                .as_deref()
                .map(|victim| victim.eq_ignore_ascii_case(killer))
                .unwrap_or(false)
            && event
                .attacker
                .as_deref()
                .map(|attacker| !attacker.eq_ignore_ascii_case(player))
                .unwrap_or(false)
    })
}

/// Собрать консольные команды в одну строку (по одной на строку).
pub fn ticks_to_console(ticks: &[ReviewTick]) -> String {
    if ticks.is_empty() {
        return "— нет тиков для разбора (нет ранних неразменянных смертей)".to_string();
    }
    ticks
        .iter()
        .map(|tick| format!("{}\n", tick.command))
        .collect::<String>()
}

// ---------------------------------------------------------------------------
// Энтри-статистика из демо
// ---------------------------------------------------------------------------

/// Посчитать энтри-статистику по событиям (первый килл раунда / первая смерть).
pub fn entry_stats_from_demo(file: &DemoFile, player: &str) -> DemoEntryStats {
    let mut stats = DemoEntryStats::default();
    if player.trim().is_empty() {
        return stats;
    }
    let tick_rate = file.tick_rate.unwrap_or(64).max(1);
    let mut rounds: Vec<u32> = file.events.iter().map(|e| e.round).collect();
    rounds.sort_unstable();
    rounds.dedup();
    for round in rounds {
        let mut round_events: Vec<&DemoEvent> = file
            .events
            .iter()
            .filter(|event| event.round == round)
            .filter(|event| {
                matches!(
                    event.event_type,
                    DemoEventType::Kill | DemoEventType::Entry | DemoEventType::Death
                )
            })
            .collect();
        round_events.sort_by(|a, b| a.tick.cmp(&b.tick));
        let first = match round_events.first() {
            Some(event) => *event,
            None => continue,
        };
        let attacker_is_player = first
            .attacker
            .as_deref()
            .map(|attacker| attacker.eq_ignore_ascii_case(player))
            .unwrap_or(false);
        let victim_is_player = first
            .victim
            .as_deref()
            .map(|victim| victim.eq_ignore_ascii_case(player))
            .unwrap_or(false);
        if !attacker_is_player && !victim_is_player {
            continue;
        }
        let side = file
            .rounds
            .iter()
            .find(|info| info.round == round)
            .and_then(|info| info.player_side);
        let bucket = match side {
            Some(Side::T) => &mut stats.t,
            Some(Side::Ct) => &mut stats.ct,
            None => &mut stats.unknown,
        };
        bucket.attempts = bucket.attempts.saturating_add(1);
        if attacker_is_player {
            bucket.kills = bucket.kills.saturating_add(1);
        }
        if victim_is_player {
            bucket.first_deaths = bucket.first_deaths.saturating_add(1);
            if is_traded(file, first, player, tick_rate) {
                bucket.trades = bucket.trades.saturating_add(1);
            }
        }
        bucket.trades = bucket.trades.min(bucket.first_deaths);
    }
    stats
}

/// Предложить записи в базу ошибок по результатам разбора.
///
/// Эвристика: каждая ранняя неразменянная смерть до 30-й секунды — кандидат
/// в `dry_peek` (если умер до контакта) или `freeze_after_entry` (если игрок
/// успел кого-то убить в этом раунде).
pub fn suggested_mistakes(
    file: &DemoFile,
    player: &str,
    ticks: &[ReviewTick],
    game_day: NaiveDate,
) -> Vec<Mistake> {
    let now = Utc::now();
    ticks
        .iter()
        .map(|tick| {
            let killed_someone = file.events.iter().any(|event| {
                event.round == tick.round
                    && event.event_type == DemoEventType::Kill
                    && event
                        .attacker
                        .as_deref()
                        .map(|attacker| attacker.eq_ignore_ascii_case(player))
                        .unwrap_or(false)
            });
            let category = if killed_someone {
                crate::models::MistakeCategory::FreezeAfterEntry
            } else {
                crate::models::MistakeCategory::DryPeek
            };
            Mistake {
                id: 0,
                game_day,
                created_at: now,
                category,
                map: file.map.clone(),
                round_no: Some(tick.round),
                tick: Some(tick.tick),
                match_ref: file.match_ref.clone(),
                note: tick.reason.clone(),
                fixed: false,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Импорт в БД
// ---------------------------------------------------------------------------

/// Импортировать разобранное демо в БД (с дедупликацией по хэшу).
pub fn import_into_db(
    db: &mut Db,
    parsed: &DemoParse,
    window_seconds: f64,
    lost_only: bool,
    limit: usize,
) -> AppResult<DemoImportReport> {
    let player = parsed.file.player.clone().unwrap_or_default();
    if player.trim().is_empty() {
        return Err(AppError::import(
            "не указан игрок демо: добавьте `--player <ник>` или поле `player` в файл",
        ));
    }
    let (demo_id, inserted, duplicate) =
        db.import_demo_file(&parsed.file, &parsed.raw_path, &parsed.hash)?;
    let ticks = review_ticks(&parsed.file, &player, window_seconds, lost_only, limit);
    let entry = entry_stats_from_demo(&parsed.file, &player);
    Ok(DemoImportReport {
        demo_id,
        match_ref: parsed.file.match_ref.clone(),
        map: parsed.file.map.clone(),
        inserted_events: inserted,
        duplicate,
        review_ticks: ticks,
        entry,
        warnings: parsed.warnings.clone(),
    })
}

/// Полный отчёт по уже импортированному демо из БД.
pub fn report_from_db(
    db: &Db,
    demo_id: i64,
    window_seconds: f64,
    lost_only: bool,
    limit: usize,
) -> AppResult<DemoImportReport> {
    let file = db.load_demo_file(demo_id)?;
    let player = file.player.clone().unwrap_or_default();
    if player.trim().is_empty() {
        return Err(AppError::import(
            "в сохранённом демо нет игрока — переимпортируйте с `--player`",
        ));
    }
    let ticks = review_ticks(&file, &player, window_seconds, lost_only, limit);
    let entry = entry_stats_from_demo(&file, &player);
    Ok(DemoImportReport {
        demo_id,
        match_ref: file.match_ref.clone(),
        map: file.map.clone(),
        inserted_events: file.events.len(),
        duplicate: true,
        review_ticks: ticks,
        entry,
        warnings: Vec::new(),
    })
}

/// Записать найденные ошибки из демо в базу (по одной категории на тик).
pub fn persist_suggested_mistakes(
    db: &Db,
    file: &DemoFile,
    ticks: &[ReviewTick],
    game_day: NaiveDate,
    player: &str,
) -> AppResult<usize> {
    let player = if player.trim().is_empty() {
        file.player.clone().unwrap_or_default()
    } else {
        player.to_string()
    };
    if player.trim().is_empty() {
        return Err(AppError::import("не указан игрок для записи ошибок"));
    }
    let suggestions = suggested_mistakes(file, &player, ticks, game_day);
    let mut inserted = 0usize;
    for mistake in suggestions {
        db.add_mistake(&mistake)?;
        inserted += 1;
    }
    Ok(inserted)
}

/// CSV со списком тиков (для отчёта и таблицы).
pub fn ticks_to_csv(ticks: &[ReviewTick]) -> AppResult<String> {
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record(["round", "tick", "command", "seconds_into_round", "weapon", "reason"])
        .map_err(AppError::Csv)?;
    for tick in ticks {
        writer
            .write_record([
                tick.round.to_string(),
                tick.tick.to_string(),
                tick.command.clone(),
                format!("{:.1}", tick.seconds_into_round),
                tick.weapon.clone(),
                tick.reason.clone(),
            ])
            .map_err(AppError::Csv)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|err| AppError::internal(format!("не удалось собрать CSV тиков: {err}")))?;
    String::from_utf8(bytes).map_err(|err| AppError::internal(format!("CSV не UTF-8: {err}")))
}

/// Проверить, что в событиях есть тики для указанного игрока.
pub fn has_player_events(file: &DemoFile, player: &str) -> bool {
    file.events.iter().any(|event| {
        event
            .attacker
            .as_deref()
            .map(|value| value.eq_ignore_ascii_case(player))
            .unwrap_or(false)
            || event
                .victim
                .as_deref()
                .map(|value| value.eq_ignore_ascii_case(player))
                .unwrap_or(false)
    })
}

/// Количество событий по типам (для отчёта об импорте).
pub fn event_type_counts(file: &DemoFile) -> std::collections::BTreeMap<&'static str, usize> {
    let mut counts: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for event in &file.events {
        *counts.entry(event.event_type.as_str()).or_insert(0) += 1;
    }
    counts
}

/// Утилита для тестов и CLI: собрать демо из «сырых» событий.
pub fn demo_from_events(
    match_ref: &str,
    map: &str,
    player: &str,
    tick_rate: u32,
    events: Vec<DemoEvent>,
) -> DemoFile {
    DemoFile {
        match_ref: match_ref.to_string(),
        map: map.to_string(),
        player: Some(player.to_string()),
        tick_rate: Some(tick_rate),
        events,
        rounds: Vec::new(),
    }
}

/// Ключи, которые обязательны в событии (для сообщений об ошибках).
pub fn required_event_keys() -> [&'static str; 3] {
    ["round", "tick", "type"]
}

/// Проверить, что выгрузка содержит события хотя бы одного раунда.
pub fn rounds_present(file: &DemoFile) -> bool {
    !file.events.is_empty()
}

/// Число уникальных раундов в демо.
pub fn round_count(file: &DemoFile) -> usize {
    let mut rounds: Vec<u32> = file.events.iter().map(|e| e.round).collect();
    rounds.sort_unstable();
    rounds.dedup();
    rounds.len()
}

/// Краткая сводка по демо для TUI.
pub fn demo_summary_line(file: &DemoFile) -> String {
    format!(
        "{} | {} | событий: {} | раундов: {} | tickrate: {}",
        if file.match_ref.is_empty() {
            "без match_ref"
        } else {
            file.match_ref.as_str()
        },
        if file.map.is_empty() { "—" } else { file.map.as_str() },
        file.events.len(),
        round_count(file),
        file.tick_rate.unwrap_or(64)
    )
}

/// Пустой объект для проверки схемы (используется в тестах и CLI-валидации).
pub fn validate_schema_presence(raw: &str) -> AppResult<()> {
    let value: Value = serde_json::from_str(raw)?;
    let object: &Map<String, Value> = value
        .as_object()
        .ok_or_else(|| AppError::import("демо-файл должен быть JSON-объектом"))?;
    if !object.contains_key("events") {
        return Err(AppError::import("нет массива `events`"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::parse_timestamp;
    use crate::models::GameClock;

    fn sample_json() -> String {
        serde_json::json!({
            "schema": "cs_grind_os.demo.v1",
            "match_ref": "1-aaaa",
            "map": "de_mirage",
            "player": "grinder",
            "tick_rate": 64,
            "rounds": [
                {"round": 1, "winner": "CT", "player_side": "T"},
                {"round": 2, "winner": "T", "player_side": "T"},
                {"round": 3, "winner": "CT", "player_side": "CT"}
            ],
            "events": [
                {"round": 1, "tick": 640, "type": "kill", "attacker": "enemyA", "victim": "grinder",
                 "weapon": "ak47", "damage": 100, "pos": [100.0, 200.0, 0.0], "seconds_into_round": 10.0},
                // размен: партнёр убивает enemyA через 2 секунды
                {"round": 1, "tick": 768, "type": "kill", "attacker": "mate", "victim": "enemyA"},
                {"round": 2, "tick": 2560, "type": "kill", "attacker": "enemyB", "victim": "grinder",
                 "weapon": "awp", "seconds_into_round": 40.0},
                {"round": 3, "tick": 3900, "type": "kill", "attacker": "grinder", "victim": "enemyC",
                 "seconds_into_round": 12.0},
                {"round": 3, "tick": 4000, "type": "kill", "attacker": "enemyD", "victim": "grinder",
                 "weapon": "m4a1", "seconds_into_round": 15.6}
            ]
        })
        .to_string()
    }

    #[test]
    fn parses_valid_demo_and_computes_hash() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        assert_eq!(parsed.file.match_ref, "1-aaaa");
        assert_eq!(parsed.file.map, "de_mirage");
        assert_eq!(parsed.file.player.as_deref(), Some("grinder"));
        assert_eq!(parsed.file.events.len(), 5);
        assert_eq!(parsed.file.rounds.len(), 3);
        assert_eq!(parsed.file.events[0].event_type, DemoEventType::Kill);
        assert_eq!(parsed.file.events[0].position, Some([100.0, 200.0, 0.0]));
        assert_eq!(parsed.hash.len(), 16);
        assert!(rounds_present(&parsed.file));
        assert_eq!(round_count(&parsed.file), 3);
    }

    #[test]
    fn hash_is_order_independent_and_content_sensitive() {
        let parsed_a = parse_json(&sample_json(), None).unwrap();
        // тот же контент, другой порядок ключей
        let reordered = serde_json::json!({
            "events": serde_json::from_str::<Value>(&sample_json()).unwrap()["events"].clone(),
            "tick_rate": 64,
            "player": "grinder",
            "map": "de_mirage",
            "match_ref": "1-aaaa",
            "rounds": serde_json::from_str::<Value>(&sample_json()).unwrap()["rounds"].clone()
        })
        .to_string();
        let parsed_b = parse_json(&reordered, None).unwrap();
        assert_eq!(parsed_a.hash, parsed_b.hash);

        let mut changed = parsed_a.file.clone();
        changed.events[0].tick += 1;
        assert_ne!(parsed_a.hash, demo_hash(&changed));
    }

    #[test]
    fn review_ticks_skip_traded_and_late_deaths() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let ticks = review_ticks(&parsed.file, "grinder", EARLY_ROUND_SECONDS, true, 10);
        // раунд 1: смерть на 10 c, но разменяна → мимо
        // раунд 2: смерть на 40 c → позже окна
        // раунд 3: смерть на 15.6 c без размена, раунд проигран (CT vs player CT? winner CT == side CT → выигран)
        assert!(ticks.is_empty(), "получили: {ticks:?}");

        let all_rounds = review_ticks(&parsed.file, "grinder", EARLY_ROUND_SECONDS, false, 10);
        assert_eq!(all_rounds.len(), 1);
        assert_eq!(all_rounds[0].round, 3);
        assert_eq!(all_rounds[0].tick, 4000);
        assert_eq!(all_rounds[0].command, "demo_gototick 4000");
        assert!(all_rounds[0].reason.contains("без размена"));
    }

    #[test]
    fn review_ticks_include_lost_rounds_when_asked() {
        // Меняем исходы: раунд 3 выигран T, значит игрок за CT проиграл.
        let mut parsed = parse_json(&sample_json(), None).unwrap();
        parsed.file.rounds[2].winner = Some(Side::T);
        let ticks = review_ticks(&parsed.file, "grinder", EARLY_ROUND_SECONDS, true, 10);
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].round, 3);
        let unlimited = review_ticks(&parsed.file, "grinder", EARLY_ROUND_SECONDS, true, 0);
        assert_eq!(unlimited.len(), 1);
    }

    #[test]
    fn window_expands_to_catch_late_deaths() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let ticks = review_ticks(&parsed.file, "grinder", 60.0, false, 10);
        assert_eq!(ticks.len(), 2, "в окне 60 c ловим и смерть на 40 c");
        assert_eq!(ticks[0].round, 2);
        assert_eq!(ticks[1].round, 3);
    }

    #[test]
    fn limit_truncates_results() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let ticks = review_ticks(&parsed.file, "grinder", 60.0, false, 1);
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].round, 2);
    }

    #[test]
    fn unknown_player_gives_no_ticks() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        assert!(review_ticks(&parsed.file, "неизвестный", 30.0, false, 10).is_empty());
        assert!(review_ticks(&parsed.file, "", 30.0, false, 10).is_empty());
    }

    #[test]
    fn entry_stats_split_by_side() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let stats = entry_stats_from_demo(&parsed.file, "grinder");
        // раунд 1 (T): первый килл enemyA→grinder → первая смерть + размен
        // раунд 2 (T): первый килл enemyB→grinder на 40 c → первая смерть
        // раунд 3 (CT): первый килл grinder→enemyC → энтри-убийство
        assert_eq!(stats.t.first_deaths, 2);
        assert_eq!(stats.t.trades, 1);
        assert_eq!(stats.t.kills, 0);
        assert_eq!(stats.ct.kills, 1);
        assert_eq!(stats.ct.first_deaths, 0);
        assert_eq!(stats.unknown.attempts, 0);
        assert_eq!(stats.total().attempts, 3);
        assert!(stats.summary().contains("энтри"));
    }

    #[test]
    fn rejects_demo_without_events() {
        let raw = serde_json::json!({"match_ref": "1-a", "rounds": []}).to_string();
        let err = parse_json(&raw, None).unwrap_err();
        assert!(err.to_string().contains("нет массива событий"));
    }

    #[test]
    fn rejects_empty_events_array() {
        let raw = serde_json::json!({"events": []}).to_string();
        assert!(parse_json(&raw, None).is_err());
    }

    #[test]
    fn invalid_events_are_collected_not_panicking() {
        let raw = serde_json::json!({
            "events": [
                {"round": 1, "tick": 10, "type": "морфинг"},
                {"round": 0, "tick": 10, "type": "kill", "attacker": "a", "victim": "b"},
                {"round": 2, "tick": -5, "type": "kill", "attacker": "a", "victim": "b"},
                {"round": 3, "tick": 500, "type": "kill", "attacker": "a", "victim": "b"}
            ]
        })
        .to_string();
        let parsed = parse_json(&raw, None).unwrap();
        assert_eq!(parsed.file.events.len(), 1);
        assert!(parsed.warnings.iter().any(|w| w.contains("отклонено")));
    }

    #[test]
    fn player_override_wins_over_file() {
        let parsed = parse_json(&sample_json(), Some("enemyD")).unwrap();
        assert_eq!(parsed.file.player.as_deref(), Some("enemyD"));
    }

    #[test]
    fn console_output_lists_commands() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let ticks = review_ticks(&parsed.file, "grinder", 60.0, false, 10);
        let console = ticks_to_console(&ticks);
        assert!(console.contains("demo_gototick 2560"));
        assert!(console.contains("demo_gototick 4000"));
        assert_eq!(
            ticks_to_console(&[]),
            "— нет тиков для разбора (нет ранних неразменянных смертей)"
        );
    }

    #[test]
    fn csv_export_of_ticks() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let ticks = review_ticks(&parsed.file, "grinder", 60.0, false, 10);
        let csv_text = ticks_to_csv(&ticks).unwrap();
        assert!(csv_text.starts_with("round,tick,command"));
        assert_eq!(csv_text.lines().count(), 3);
    }

    #[test]
    fn import_is_deduplicated_in_db() {
        let mut db = Db::in_memory().unwrap();
        let parsed = parse_json(&sample_json(), None).unwrap();
        let first = import_into_db(&mut db, &parsed, 60.0, false, 10).unwrap();
        assert!(!first.duplicate);
        assert_eq!(first.inserted_events, 5);
        assert_eq!(first.review_ticks.len(), 2);
        let second = import_into_db(&mut db, &parsed, 60.0, false, 10).unwrap();
        assert!(second.duplicate);
        assert_eq!(second.inserted_events, 0);
        assert_eq!(db.stats().unwrap().demos, 1);

        // повторный отчёт из БД даёт те же тики
        let report = report_from_db(&db, first.demo_id, 60.0, false, 10).unwrap();
        assert_eq!(report.review_ticks.len(), 2);
        assert_eq!(report.entry.ct.kills, 1);
    }

    #[test]
    fn suggested_mistakes_are_persisted() {
        let mut db = Db::in_memory().unwrap();
        let parsed = parse_json(&sample_json(), None).unwrap();
        let clock = GameClock::default();
        let day = clock.game_day(parse_timestamp("2026-01-05T12:00:00Z").unwrap());
        let report = import_into_db(&mut db, &parsed, 60.0, false, 10).unwrap();
        let stored = persist_suggested_mistakes(
            &db,
            &parsed.file,
            &report.review_ticks,
            day,
            "grinder",
        )
        .unwrap();
        assert_eq!(stored, 2);
        let mistakes = db.mistakes_since(day).unwrap();
        assert_eq!(mistakes.len(), 2);
        assert!(mistakes.iter().all(|m| m.tick.is_some()));
        assert!(mistakes
            .iter()
            .any(|m| m.category == crate::models::MistakeCategory::DryPeek));
    }

    #[test]
    fn schema_helpers() {
        assert!(validate_schema_presence("{\"events\": []}").is_ok());
        assert!(validate_schema_presence("{}").is_err());
        assert!(validate_schema_presence("[]").is_err());
        assert_eq!(required_event_keys(), ["round", "tick", "type"]);
        assert!(has_player_events(
            &parse_json(&sample_json(), None).unwrap().file,
            "grinder"
        ));
    }

    #[test]
    fn event_type_counts_work() {
        let parsed = parse_json(&sample_json(), None).unwrap();
        let counts = event_type_counts(&parsed.file);
        assert_eq!(counts.get("kill"), Some(&5));
        assert!(demo_summary_line(&parsed.file).contains("1-aaaa"));
    }

    #[test]
    fn demo_from_events_helper() {
        let file = demo_from_events("1-x", "de_nuke", "p", 128, Vec::new());
        assert_eq!(file.tick_rate, Some(128));
        assert!(!rounds_present(&file));
        assert_eq!(round_count(&file), 0);
    }
}
