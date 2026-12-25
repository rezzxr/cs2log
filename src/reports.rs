//! Отчёты и экспорт: текстовый, Markdown, CSV и JSON.
//!
//! Периоды: день, 7 дней, последние 30 матчей и весь 30-дневный челлендж.
//! Недельный чек-ин собирается отдельно — без воды, только цифры и фокус.

use std::path::{Path, PathBuf};

use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::coach::CoachPlan;
use crate::error::{AppError, AppResult};
use crate::metrics::{
    cs_seconds, daily_performance, faceit_day_summary, fixed_habits, group_matches_by_day,
    playtime_impact, session_hs_pct, session_kd, session_kpm, top_mistakes, weapon_totals, Analysis,
    MatchAggregate, WarmupComparison, compare_warmup_days,
};
use crate::models::{
    fmt_f64, fmt_hms, fmt_day, fmt_ts, fmt_minutes, CsSession, FaceitMatch, GameClock, SensEntry,
};

/// Единый загрузчик данных для CLI и TUI.
#[derive(Debug, Clone)]
pub struct LoadedContext {
    pub analysis: Analysis,
    pub config: crate::models::Config,
    pub profiles: Vec<crate::models::Profile>,
    pub sens_history: Vec<SensEntry>,
}

/// Собрать аналитику из БД (активные профили, 400 дней истории).
pub fn load_context(db: &crate::db::Db) -> AppResult<LoadedContext> {
    use crate::metrics::build_analysis;
    let config = db.load_config()?;
    let clock = config.clock()?;
    let today = clock.game_day(Utc::now());
    let challenge = db
        .challenge()?
        .unwrap_or_else(|| crate::models::Challenge::default_from(today));
    let faceit_profile = db.active_profile(crate::models::Platform::Faceit)?;
    let cs_profile = db.active_profile(crate::models::Platform::Cybershoke)?;
    let matches = match &faceit_profile {
        Some(profile) => db.faceit_matches_all(profile.id)?,
        None => Vec::new(),
    };
    let activities = match &cs_profile {
        Some(profile) => db.cs_activities_all(profile.id)?,
        None => Vec::new(),
    };
    let from_day = today
        .checked_sub_signed(chrono::Duration::days(400))
        .unwrap_or(today);
    let sleep = db.sleep_between(from_day, today)?;
    let warmups = match &cs_profile {
        Some(profile) => db.warmups_between(profile.id, from_day, today)?,
        None => Vec::new(),
    };
    let mistakes = db.mistakes_since(from_day)?;
    let analysis = build_analysis(
        matches,
        activities,
        sleep,
        warmups,
        mistakes,
        challenge.clone(),
        clock,
        config.idle_threshold_minutes,
        today,
    );
    let profiles = db.list_profiles(None)?;
    let sens_history = db.sens_between(from_day, today)?;
    Ok(LoadedContext {
        analysis,
        config,
        profiles,
        sens_history,
    })
}

/// Построить план рекомендаций по загруженному контексту.
pub fn plan_for_context(context: &LoadedContext) -> CoachPlan {
    crate::coach::build_plan(
        &context.analysis,
        context.config.daily_match_max,
        context.config.daily_dm_target.max(crate::models::DAILY_DM_TARGET),
        &context.sens_history,
    )
}

/// Формат отчёта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    Text,
    Markdown,
    Json,
    Csv,
}

impl ReportFormat {
    pub fn parse(raw: &str) -> AppResult<Self> {
        match crate::models::normalize_token(raw).as_str() {
            "text" | "txt" | "plain" => Ok(ReportFormat::Text),
            "markdown" | "md" => Ok(ReportFormat::Markdown),
            "json" => Ok(ReportFormat::Json),
            "csv" => Ok(ReportFormat::Csv),
            other => Err(AppError::validation(format!(
                "неизвестный формат `{other}` (text, markdown, json, csv)"
            ))),
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            ReportFormat::Text => "txt",
            ReportFormat::Markdown => "md",
            ReportFormat::Json => "json",
            ReportFormat::Csv => "csv",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ReportFormat::Text => "text",
            ReportFormat::Markdown => "markdown",
            ReportFormat::Json => "json",
            ReportFormat::Csv => "csv",
        }
    }
}

/// Период отчёта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportScope {
    Day,
    Week,
    Last30Matches,
    Cycle,
}

impl ReportScope {
    pub fn parse(raw: &str) -> AppResult<Self> {
        match crate::models::normalize_token(raw).as_str() {
            "day" | "день" => Ok(ReportScope::Day),
            "week" | "7d" | "неделя" => Ok(ReportScope::Week),
            "matches" | "30m" | "last30" | "last30matches" => Ok(ReportScope::Last30Matches),
            "cycle" | "challenge" | "30d" | "цикл" => Ok(ReportScope::Cycle),
            other => Err(AppError::validation(format!(
                "неизвестный период `{other}` (day, week, matches, cycle)"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ReportScope::Day => "day",
            ReportScope::Week => "week",
            ReportScope::Last30Matches => "last30-matches",
            ReportScope::Cycle => "cycle",
        }
    }

    pub fn ru(&self) -> &'static str {
        match self {
            ReportScope::Day => "день",
            ReportScope::Week => "7 дней",
            ReportScope::Last30Matches => "последние 30 матчей",
            ReportScope::Cycle => "30-дневный цикл",
        }
    }
}

/// Каталог экспорта по умолчанию (`./data/exports`).
pub fn default_export_dir() -> PathBuf {
    crate::db::data_dir().join("exports")
}

// ---------------------------------------------------------------------------
// Недельный чек-ин
// ---------------------------------------------------------------------------

/// Недельный чек-ин: цифры за 7 дней и фокус следующей недели.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeeklyCheckin {
    pub from_day: NaiveDate,
    pub to_day: NaiveDate,
    pub dm_kills: u32,
    pub dm_target: u32,
    pub matches: usize,
    pub faceit_hours: f64,
    pub avg_kills: f64,
    pub adr: f64,
    pub entry_diff: i64,
    pub entry_success_pct: f64,
    pub hs_pct: f64,
    pub kd: f64,
    pub main_mistake: Option<(String, usize)>,
    pub fixed_habits: usize,
    pub sleep_hours_avg: Option<f64>,
    pub days_over_limit: usize,
    pub next_focus: String,
}

/// Собрать недельный чек-ин.
pub fn weekly_checkin(analysis: &Analysis, plan: &CoachPlan) -> WeeklyCheckin {
    let to_day = analysis.today;
    let from_day = analysis
        .today
        .checked_sub_signed(chrono::Duration::days(6))
        .unwrap_or(analysis.today);
    let matches = analysis.window_matches(7);
    let aggregate = MatchAggregate::from_matches(&matches);
    let sessions = analysis.window_sessions(7);
    let dm_kills = sessions
        .iter()
        .filter(|s| s.mode.counts_for_dm_target())
        .map(|s| s.kills)
        .sum();
    let daily_target = analysis.challenge.daily_target();
    let mistakes = analysis.mistakes_window(7);
    let top = top_mistakes(&mistakes, 1);
    let sleep_logs: Vec<&crate::models::SleepLog> = analysis
        .sleep
        .iter()
        .filter(|log| log.game_day >= from_day && log.game_day <= to_day)
        .collect();
    let sleep_hours_avg = if sleep_logs.is_empty() {
        None
    } else {
        Some(
            sleep_logs
                .iter()
                .map(|log| log.duration_minutes as f64 / 60.0)
                .sum::<f64>()
                / sleep_logs.len() as f64,
        )
    };
    let grouped = group_matches_by_day(&matches, &analysis.clock);
    let days_over_limit = grouped
        .values()
        .filter(|group| group.len() > plan.daily_match_limit as usize)
        .count();
    let faceit_seconds: i64 = grouped
        .keys()
        .map(|day| {
            faceit_day_summary(*day, grouped.get(day).map(|v| v.as_slice()).unwrap_or(&[]))
                .net_play_seconds
        })
        .sum();
    WeeklyCheckin {
        from_day,
        to_day,
        dm_kills,
        dm_target: daily_target.saturating_mul(7),
        matches: matches.len(),
        faceit_hours: faceit_seconds as f64 / 3600.0,
        avg_kills: aggregate.avg_kills(),
        adr: aggregate.adr(),
        entry_diff: aggregate.entry_diff(),
        entry_success_pct: aggregate.entry_success_pct(),
        hs_pct: aggregate.hs_pct(),
        kd: aggregate.kd(),
        main_mistake: top.first().map(|(category, total, _)| (category.as_str().to_string(), *total)),
        fixed_habits: fixed_habits(&mistakes),
        sleep_hours_avg,
        days_over_limit,
        next_focus: plan.weekly_focus.clone(),
    }
}

/// Текст недельного чек-ина (используется в `cs_grind_os stats --week`).
pub fn render_weekly_checkin(checkin: &WeeklyCheckin, markdown: bool) -> String {
    let mut lines = Vec::new();
    let arrow = if markdown { "###" } else { "==" };
    lines.push(format!(
        "{arrow} Недельный чек-ин {} — {}",
        fmt_day(checkin.from_day),
        checkin.to_day.format("%Y-%m-%d")
    ));
    lines.push(format!(
        "DM-киллы: {} / {} ({})",
        checkin.dm_kills,
        checkin.dm_target,
        if checkin.dm_kills >= checkin.dm_target {
            "план недели закрыт"
        } else {
            "недобор"
        }
    ));
    lines.push(format!(
        "FACEIT: {} матчей, {:.1} ч чистого времени",
        checkin.matches, checkin.faceit_hours
    ));
    lines.push(format!(
        "AVG {:.1} · K/D {:.2} · ADR {:.0} · HS% {:.0} · Entry Diff {:+} · Entry Success {:.0}%",
        checkin.avg_kills,
        checkin.kd,
        checkin.adr,
        checkin.hs_pct,
        checkin.entry_diff,
        checkin.entry_success_pct
    ));
    if let Some(sleep) = checkin.sleep_hours_avg {
        lines.push(format!("Сон: {sleep:.1} ч в среднем за ночь"));
    } else {
        lines.push("Сон: нет данных (`sleep add`)".to_string());
    }
    if checkin.days_over_limit > 0 {
        lines.push(format!(
            "Дней с превышением лимита каток: {}",
            checkin.days_over_limit
        ));
    }
    match &checkin.main_mistake {
        Some((category, count)) => {
            lines.push(format!("Главная ошибка недели: {category} ({count} раз)"));
        }
        None => lines.push("Главная ошибка недели: не зафиксирована (`mistake add`)".to_string()),
    }
    lines.push(format!("Исправлено привычек: {}", checkin.fixed_habits));
    lines.push(format!("Фокус следующей недели: {}", checkin.next_focus));
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Общая сборка отчётов
// ---------------------------------------------------------------------------

/// Построить отчёт в выбранном формате.
pub fn build_report(
    analysis: &Analysis,
    plan: &CoachPlan,
    scope: ReportScope,
    format: ReportFormat,
) -> AppResult<String> {
    match format {
        ReportFormat::Json => json_report(analysis, plan, scope),
        ReportFormat::Csv => csv_report(analysis, plan, scope),
        ReportFormat::Text => Ok(text_report(analysis, plan, scope)),
        ReportFormat::Markdown => Ok(markdown_report(analysis, plan, scope)),
    }
}

/// Сохранить отчёт в файл и вернуть путь.
pub fn export_report(
    analysis: &Analysis,
    plan: &CoachPlan,
    scope: ReportScope,
    format: ReportFormat,
    dir: &Path,
) -> AppResult<PathBuf> {
    let content = build_report(analysis, plan, scope, format)?;
    std::fs::create_dir_all(dir)
        .map_err(|err| AppError::io(format!("создание каталога {}", dir.display()), err))?;
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let file_name = format!(
        "cs_grind_{}_{}_{}.{}",
        scope.as_str(),
        fmt_day(analysis.today),
        stamp,
        format.extension()
    );
    let path = dir.join(file_name);
    std::fs::write(&path, content)
        .map_err(|err| AppError::io(format!("запись отчёта {}", path.display()), err))?;
    Ok(path)
}

/// Сохранить CSV с матчами FACEIT.
pub fn export_matches_csv(matches: &[FaceitMatch], dir: &Path) -> AppResult<PathBuf> {
    let content = crate::sources::faceit::matches_to_csv(matches)?;
    write_file(dir, "cs_grind_matches", "csv", &content)
}

/// Сохранить JSON с матчами FACEIT.
pub fn export_matches_json(matches: &[FaceitMatch], dir: &Path) -> AppResult<PathBuf> {
    let content = crate::sources::faceit::matches_to_json(matches)?;
    write_file(dir, "cs_grind_matches", "json", &content)
}

/// Сохранить CSV с сессиями CYBERSHOKE.
pub fn export_sessions_csv(sessions: &[CsSession], clock: &GameClock, dir: &Path) -> AppResult<PathBuf> {
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record([
            "game_day",
            "started_local",
            "ended_local",
            "mode",
            "map",
            "server",
            "minutes",
            "kills",
            "deaths",
            "assists",
            "headshots",
            "damage",
            "kd",
            "kpm",
            "hs_pct",
            "classification",
        ])
        .map_err(AppError::Csv)?;
    for session in sessions {
        writer
            .write_record([
                fmt_day(session.game_day),
                clock.local_dt(session.started_at),
                clock.local_dt(session.ended_at),
                session.mode.as_str().to_string(),
                session.map.clone(),
                session.server.clone(),
                session.duration_minutes().to_string(),
                session.kills.to_string(),
                session.deaths.to_string(),
                session.assists.to_string(),
                session.headshots.to_string(),
                session.damage.to_string(),
                fmt_f64(session_kd(session), 2),
                fmt_f64(session_kpm(session), 2),
                fmt_f64(session_hs_pct(session), 1),
                session.classification.as_str().to_string(),
            ])
            .map_err(AppError::Csv)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|err| AppError::internal(format!("не удалось собрать CSV сессий: {err}")))?;
    let content = String::from_utf8(bytes)
        .map_err(|err| AppError::internal(format!("CSV не UTF-8: {err}")))?;
    write_file(dir, "cs_grind_sessions", "csv", &content)
}

fn write_file(dir: &Path, stem: &str, extension: &str, content: &str) -> AppResult<PathBuf> {
    std::fs::create_dir_all(dir)
        .map_err(|err| AppError::io(format!("создание каталога {}", dir.display()), err))?;
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let path = dir.join(format!("{stem}_{stamp}.{extension}"));
    std::fs::write(&path, content)
        .map_err(|err| AppError::io(format!("запись {}", path.display()), err))?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// Набор данных для отчёта (общий для text/markdown/json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayReportData {
    pub day: String,
    pub challenge_day: u32,
    pub challenge_days: u32,
    pub dm_kills_today: u32,
    pub dm_target_today: u32,
    pub dm_total: u32,
    pub dm_target_total: u32,
    pub dm_delta: i64,
    pub streak_days: u32,
    pub forecast_close: Option<String>,
    pub matches_today: usize,
    pub faceit_net_seconds: i64,
    pub faceit_pause_seconds: i64,
    pub cs_minutes: i64,
    pub total_seconds: i64,
    pub dm_before_first_match: u32,
    pub full_warmup: bool,
    pub avg_kills: f64,
    pub kd: f64,
    pub adr: f64,
    pub hs_pct: f64,
    pub entry_diff: i64,
    pub entry_success_pct: f64,
    pub traded_death_pct: f64,
    pub multi_kill_impact: f64,
    pub matches: Vec<MatchRow>,
    pub sessions: Vec<SessionRow>,
    pub mistakes: Vec<MistakeRow>,
    pub plan: PlanBlock,
    pub sleep_minutes: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchRow {
    pub time: String,
    pub match_id: String,
    pub map: String,
    pub score: String,
    pub outcome: String,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub adr: f64,
    pub rounds: u32,
    pub hs: u32,
    pub multi_kills: u32,
    pub entry_diff: i64,
    pub elo_delta: Option<i32>,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRow {
    pub start_local: String,
    pub end_local: String,
    pub minutes: i64,
    pub mode: String,
    pub map: String,
    pub kills: u32,
    pub deaths: u32,
    pub kd: f64,
    pub kpm: f64,
    pub hs_pct: f64,
    pub classification: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MistakeRow {
    pub category: String,
    pub total: usize,
    pub fixed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanBlock {
    pub main_task: String,
    pub task_ru: String,
    pub drill: String,
    pub warmup_kills: u32,
    pub warmup_max_minutes: u32,
    pub daily_match_limit: u32,
    pub anti_tilt: bool,
    pub anti_tilt_reasons: Vec<String>,
    pub sens_ok: bool,
    pub sens_message: String,
    pub weekly_focus: String,
    pub notes: Vec<String>,
}

/// Собрать структурированные данные дневного отчёта.
pub fn day_report_data(analysis: &Analysis, plan: &CoachPlan, day: NaiveDate) -> DayReportData {
    let view = analysis.day(day);
    let aggregate = MatchAggregate::from_matches(&view.matches);
    let top = top_mistakes(&analysis.mistakes_window(30), 3)
        .into_iter()
        .map(|(category, total, fixed)| MistakeRow {
            category: category.as_str().to_string(),
            total,
            fixed,
        })
        .collect();
    let dm_target_today = analysis.challenge.daily_target();
    DayReportData {
        day: fmt_day(day),
        challenge_day: analysis.progress.day_index,
        challenge_days: analysis.challenge.days,
        dm_kills_today: view.totals.dm_kills,
        dm_target_today,
        dm_total: analysis.progress.total_kills,
        dm_target_total: analysis.progress.target_kills,
        dm_delta: analysis.progress.delta_kills,
        streak_days: analysis.progress.streak_days,
        forecast_close: analysis.progress.forecast_close.map(fmt_day),
        matches_today: view.match_count(),
        faceit_net_seconds: view.totals.faceit.net_play_seconds,
        faceit_pause_seconds: view.totals.faceit.pause_seconds,
        cs_minutes: view.totals.cs_minutes,
        total_seconds: view.totals.total_seconds,
        dm_before_first_match: view.totals.dm_kills_before_first_match,
        full_warmup: view.totals.has_full_warmup,
        avg_kills: aggregate.avg_kills(),
        kd: aggregate.kd(),
        adr: aggregate.adr(),
        hs_pct: aggregate.hs_pct(),
        entry_diff: aggregate.entry_diff(),
        entry_success_pct: aggregate.entry_success_pct(),
        traded_death_pct: aggregate.traded_death_pct(),
        multi_kill_impact: aggregate.multi_kill_impact(),
        matches: view
            .matches
            .iter()
            .map(|m| match_row(m, &analysis.clock))
            .collect(),
        sessions: view
            .sessions
            .iter()
            .map(|s| session_row(s, &analysis.clock))
            .collect(),
        mistakes: top,
        plan: plan_block(plan),
        sleep_minutes: analysis.sleep_minutes(day),
    }
}

fn match_row(m: &FaceitMatch, clock: &GameClock) -> MatchRow {
    let aggregate = MatchAggregate::from_matches(std::slice::from_ref(m));
    MatchRow {
        time: format!("{}–{}", clock.local_hm(m.started_at), clock.local_hm(m.finished_at)),
        match_id: m.display_id(),
        map: m.map.clone(),
        score: m.score.clone(),
        outcome: m.outcome.ru().to_string(),
        kills: m.kills,
        deaths: m.deaths,
        assists: m.assists,
        adr: aggregate.adr(),
        rounds: m.rounds,
        hs: m.headshots,
        multi_kills: m.multi_kills(),
        entry_diff: m.entry_t.diff() + m.entry_ct.diff(),
        elo_delta: match (m.elo_before, m.elo_after) {
            (Some(before), Some(after)) => Some(after - before),
            _ => None,
        },
        state: m.state.as_str().to_string(),
    }
}

fn session_row(session: &CsSession, clock: &GameClock) -> SessionRow {
    SessionRow {
        start_local: clock.local_hm(session.started_at),
        end_local: clock.local_hm(session.ended_at),
        minutes: session.duration_minutes(),
        mode: session.mode.as_str().to_string(),
        map: session.map.clone(),
        kills: session.kills,
        deaths: session.deaths,
        kd: session_kd(session),
        kpm: session_kpm(session),
        hs_pct: session_hs_pct(session),
        classification: session.classification.as_str().to_string(),
    }
}

fn plan_block(plan: &CoachPlan) -> PlanBlock {
    PlanBlock {
        main_task: plan.main_task.as_str().to_string(),
        task_ru: plan.main_task.ru().to_string(),
        drill: plan.drill.clone(),
        warmup_kills: plan.warmup_kills,
        warmup_max_minutes: plan.warmup_max_minutes,
        daily_match_limit: plan.daily_match_limit,
        anti_tilt: plan.anti_tilt.active,
        anti_tilt_reasons: plan.anti_tilt.reasons.clone(),
        sens_ok: plan.sens.ok,
        sens_message: plan.sens.message.clone(),
        weekly_focus: plan.weekly_focus.clone(),
        notes: plan.notes.clone(),
    }
}

/// Данные окна (7 дней / 30 матчей / цикл).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowReportData {
    pub scope: String,
    pub from_day: String,
    pub to_day: String,
    pub matches: usize,
    pub dm_kills: u32,
    pub dm_target: u32,
    pub faceit_hours: f64,
    pub cs_hours: f64,
    pub avg_kills: f64,
    pub kd: f64,
    pub kpr: f64,
    pub dpr: f64,
    pub adr: f64,
    pub hs_pct: f64,
    pub entry_kills: u32,
    pub first_deaths: u32,
    pub entry_diff: i64,
    pub entry_success_pct: f64,
    pub entry_attempt_pct: f64,
    pub entry_kills_per_round: f64,
    pub traded_death_pct: f64,
    pub multi_kill_impact: f64,
    pub win_rate_pct: f64,
    pub entry_t: EntryBlock,
    pub entry_ct: EntryBlock,
    pub per_day: Vec<DayLine>,
    pub weapons: Vec<(String, u32)>,
    pub warmup: WarmupBlock,
    pub mistakes: Vec<MistakeRow>,
    pub plan: PlanBlock,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryBlock {
    pub attempts: u32,
    pub kills: u32,
    pub first_deaths: u32,
    pub trades: u32,
    pub success_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayLine {
    pub day: String,
    pub matches: usize,
    pub dm_kills: u32,
    pub adr: f64,
    pub avg_kills: f64,
    pub entry_diff: i64,
    pub net_hours: f64,
    pub full_warmup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmupBlock {
    pub full_days: usize,
    pub no_warmup_days: usize,
    pub adr_full: f64,
    pub adr_none: f64,
    pub adr_delta: f64,
    pub avg_full: f64,
    pub avg_none: f64,
}

/// Собрать структурированные данные оконного отчёта.
pub fn window_report_data(analysis: &Analysis, plan: &CoachPlan, scope: ReportScope) -> WindowReportData {
    let (matches, days_back, from_day) = match scope {
        ReportScope::Week => {
            let from = analysis
                .today
                .checked_sub_signed(chrono::Duration::days(6))
                .unwrap_or(analysis.today);
            (analysis.window_matches(7), 7, from)
        }
        ReportScope::Last30Matches => {
            let matches = analysis.last_matches(30);
            let from = matches
                .first()
                .map(|m| analysis.clock.game_day(m.started_at))
                .unwrap_or(analysis.today);
            (matches, 30, from)
        }
        ReportScope::Cycle => (analysis.challenge_matches(), analysis.challenge.days as i64, analysis.challenge.started_on),
        ReportScope::Day => {
            let view = analysis.today_view();
            (view.matches, 1, analysis.today)
        }
    };
    let aggregate = MatchAggregate::from_matches(&matches);
    let sessions = analysis.window_sessions(days_back);
    let dm_kills: u32 = sessions
        .iter()
        .filter(|s| s.mode.counts_for_dm_target())
        .map(|s| s.kills)
        .sum();
    let grouped = group_matches_by_day(&matches, &analysis.clock);
    let faceit_seconds: i64 = grouped
        .iter()
        .map(|(day, group)| faceit_day_summary(*day, group).net_play_seconds)
        .sum();
    let cs_seconds_total = cs_seconds(&sessions);
    let mut per_day = Vec::new();
    let mut day_views = Vec::new();
    for (day, group) in grouped.iter() {
        let view = analysis.day(*day);
        let day_aggregate = MatchAggregate::from_matches(group);
        per_day.push(DayLine {
            day: fmt_day(*day),
            matches: group.len(),
            dm_kills: view.totals.dm_kills,
            adr: day_aggregate.adr(),
            avg_kills: day_aggregate.avg_kills(),
            entry_diff: day_aggregate.entry_diff(),
            net_hours: view.totals.faceit.net_hours(),
            full_warmup: view.totals.has_full_warmup,
        });
        day_views.push(view);
    }
    let warmup = compare_warmup_days(&day_views);
    let top = top_mistakes(&analysis.mistakes_window(days_back.max(1)), 3)
        .into_iter()
        .map(|(category, total, fixed)| MistakeRow {
            category: category.as_str().to_string(),
            total,
            fixed,
        })
        .collect();
    let weapons: Vec<(String, u32)> = {
        let mut totals: Vec<(String, u32)> = weapon_totals(&sessions).into_iter().collect();
        totals.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        totals
    };
    WindowReportData {
        scope: scope.as_str().to_string(),
        from_day: fmt_day(from_day),
        to_day: fmt_day(analysis.today),
        matches: matches.len(),
        dm_kills,
        dm_target: analysis.challenge.daily_target().saturating_mul(days_back.max(1) as u32),
        faceit_hours: faceit_seconds as f64 / 3600.0,
        cs_hours: cs_seconds_total as f64 / 3600.0,
        avg_kills: aggregate.avg_kills(),
        kd: aggregate.kd(),
        kpr: aggregate.kpr(),
        dpr: aggregate.dpr(),
        adr: aggregate.adr(),
        hs_pct: aggregate.hs_pct(),
        entry_kills: aggregate.entry().kills,
        first_deaths: aggregate.entry().first_deaths,
        entry_diff: aggregate.entry_diff(),
        entry_success_pct: aggregate.entry_success_pct(),
        entry_attempt_pct: aggregate.entry_attempt_pct(),
        entry_kills_per_round: aggregate.entry_kills_per_round(),
        traded_death_pct: aggregate.traded_death_pct(),
        multi_kill_impact: aggregate.multi_kill_impact(),
        win_rate_pct: aggregate.win_rate_pct(),
        entry_t: entry_block(aggregate.entry_t),
        entry_ct: entry_block(aggregate.entry_ct),
        per_day,
        weapons,
        warmup: warmup_block(&warmup),
        mistakes: top,
        plan: plan_block(plan),
    }
}

fn entry_block(entry: crate::models::EntryStats) -> EntryBlock {
    EntryBlock {
        attempts: entry.attempts,
        kills: entry.kills,
        first_deaths: entry.first_deaths,
        trades: entry.trades,
        success_pct: if entry.kills + entry.first_deaths == 0 {
            0.0
        } else {
            entry.kills as f64 / (entry.kills + entry.first_deaths) as f64 * 100.0
        },
    }
}

fn warmup_block(warmup: &WarmupComparison) -> WarmupBlock {
    WarmupBlock {
        full_days: warmup.full_days,
        no_warmup_days: warmup.no_days,
        adr_full: warmup.full_warmup.adr(),
        adr_none: warmup.no_warmup.adr(),
        adr_delta: warmup.adr_delta,
        avg_full: warmup.full_warmup.avg_kills(),
        avg_none: warmup.no_warmup.avg_kills(),
    }
}

// ---------------------------------------------------------------------------
// Текстовый отчёт
// ---------------------------------------------------------------------------

fn text_report(analysis: &Analysis, plan: &CoachPlan, scope: ReportScope) -> String {
    match scope {
        ReportScope::Day => {
            let data = day_report_data(analysis, plan, analysis.today);
            text_day(&data, analysis, analysis.today)
        }
        _ => {
            let data = window_report_data(analysis, plan, scope);
            text_window(&data)
        }
    }
}

fn text_day(data: &DayReportData, analysis: &Analysis, day: NaiveDate) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "=== CS_GRIND_OS · {} ({}) · день {}/{} ===",
        data.day,
        analysis.clock.day_label(day),
        data.challenge_day,
        data.challenge_days
    ));
    lines.push(format!(
        "DM: {}/{} сегодня · всего {}/{} · {:+.0} к графику · стрик {} дн.{}",
        data.dm_kills_today,
        data.dm_target_today,
        data.dm_total,
        data.dm_target_total,
        data.dm_delta as f64,
        data.streak_days,
        data.forecast_close
            .as_ref()
            .map(|day| format!(" · прогноз закрытия: {day}"))
            .unwrap_or_default()
    ));
    lines.push(format!(
        "FACEIT: {} матч(ей) · чистое время {} · паузы {} мин · сессия {}",
        data.matches_today,
        fmt_hms(data.faceit_net_seconds),
        data.faceit_pause_seconds / 60,
        fmt_hms(data.faceit_net_seconds + data.faceit_pause_seconds)
    ));
    lines.push(format!(
        "Всего за день (DM + KZ + FACEIT): {} ч · CYBERSHOKE {} мин",
        fmt_f64(data.total_seconds as f64 / 3600.0, 1),
        data.cs_minutes
    ));
    lines.push(format!(
        "Разминка до первой катки: {} киллов ({})",
        data.dm_before_first_match,
        if data.full_warmup { "полная" } else { "неполная" }
    ));
    lines.push(format!(
        "Показатели: AVG {:.1} · K/D {:.2} · ADR {:.0} · HS% {:.0} · Entry Diff {:+} · Entry Success {:.0}% · Traded Death {:.0}% · Multi-kill {:.0}%",
        data.avg_kills,
        data.kd,
        data.adr,
        data.hs_pct,
        data.entry_diff,
        data.entry_success_pct,
        data.traded_death_pct,
        data.multi_kill_impact
    ));
    if let Some(sleep) = data.sleep_minutes {
        lines.push(format!("Сон: {} ч {} мин", sleep / 60, sleep % 60));
    }
    if !data.matches.is_empty() {
        lines.push(String::new());
        lines.push("Матчи:".to_string());
        lines.push(
            "  время            карта       счёт    исход  K/D/A      ADR  раунды  HS  multi  entry  эло   статус"
                .to_string(),
        );
        for row in &data.matches {
            lines.push(format!(
                "  {:<16} {:<11} {:<7} {:<6} {:>2}/{:<2}/{:<2} {:>4.0} {:>6} {:>3} {:>5} {:>+5} {:>5} {}",
                row.time,
                row.map,
                row.score,
                short_outcome(&row.outcome),
                row.kills,
                row.deaths,
                row.assists,
                row.adr,
                row.rounds,
                row.hs,
                row.multi_kills,
                row.entry_diff,
                row.elo_delta.map(|v| format!("{v:+}")).unwrap_or_else(|| "—".to_string()),
                row.state
            ));
        }
    }
    if !data.sessions.is_empty() {
        lines.push(String::new());
        lines.push("Сессии CYBERSHOKE:".to_string());
        lines.push(
            "  время        мин  режим    карта        K/D      KPM   HS%   тип"
                .to_string(),
        );
        for row in &data.sessions {
            lines.push(format!(
                "  {}-{}  {:>3}  {:<8} {:<11} {:>2}/{:<2} {:>5.2} {:>4.0}%  {}",
                row.start_local,
                row.end_local,
                row.minutes,
                row.mode,
                truncate(&row.map, 11),
                row.kills,
                row.deaths,
                row.kpm,
                row.hs_pct,
                row.classification
            ));
        }
    }
    if !data.mistakes.is_empty() {
        lines.push(String::new());
        lines.push("Ошибки (30 дней):".to_string());
        for row in &data.mistakes {
            lines.push(format!(
                "  {:<20} {:>3} раз · исправлено {}",
                row.category, row.total, row.fixed
            ));
        }
    }
    lines.push(String::new());
    lines.push("План на следующую сессию:".to_string());
    lines.push(format!(
        "  задача: {} ({})\n  упражнение: {}\n  разминка: {} киллов ≤ {} мин\n  лимит каток: {}",
        data.plan.main_task,
        data.plan.task_ru,
        data.plan.drill,
        data.plan.warmup_kills,
        data.plan.warmup_max_minutes,
        data.plan.daily_match_limit
    ));
    if data.plan.anti_tilt {
        lines.push(format!(
            "  АНТИ-ТИЛЬТ: {}",
            data.plan.anti_tilt_reasons.join("; ")
        ));
    }
    lines.push(format!("  фокус недели: {}", data.plan.weekly_focus));
    lines.join("\n")
}

fn text_window(data: &WindowReportData) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "=== CS_GRIND_OS · {} · {} — {} ===",
        data.scope, data.from_day, data.to_day
    ));
    lines.push(format!(
        "Матчей: {} · AVG {:.1} · K/D {:.2} · KPR {:.2} · DPR {:.2} · ADR {:.0} · HS% {:.0} · Winrate {:.0}%",
        data.matches, data.avg_kills, data.kd, data.kpr, data.dpr, data.adr, data.hs_pct, data.win_rate_pct
    ));
    lines.push(format!(
        "Энтри: убийств {} · первых смертей {} · Diff {:+} · Success {:.0}% · Attempt {:.0}% · EK/R {:.2}",
        data.entry_kills,
        data.first_deaths,
        data.entry_diff,
        data.entry_success_pct,
        data.entry_attempt_pct,
        data.entry_kills_per_round
    ));
    lines.push(format!(
        "T: {}/{} (Success {:.0}%) · CT: {}/{} (Success {:.0}%) · Traded Death {:.0}% · Multi-kill {:.0}%",
        data.entry_t.kills,
        data.entry_t.first_deaths,
        data.entry_t.success_pct,
        data.entry_ct.kills,
        data.entry_ct.first_deaths,
        data.entry_ct.success_pct,
        data.traded_death_pct,
        data.multi_kill_impact
    ));
    lines.push(format!(
        "Время: FACEIT {:.1} ч · CYBERSHOKE {:.1} ч · DM-киллов {} / {}",
        data.faceit_hours, data.cs_hours, data.dm_kills, data.dm_target
    ));
    lines.push(format!(
        "Разминка: дней с полной {} (ADR {:.0}) против {} без неё (ADR {:.0}) · Δ {:+.0}",
        data.warmup.full_days,
        data.warmup.adr_full,
        data.warmup.no_warmup_days,
        data.warmup.adr_none,
        data.warmup.adr_delta
    ));
    if !data.weapons.is_empty() {
        let weapons = data
            .weapons
            .iter()
            .take(7)
            .map(|(weapon, kills)| format!("{weapon}={kills}"))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("Оружие: {weapons}"));
    }
    if !data.per_day.is_empty() {
        lines.push(String::new());
        lines.push("По дням:".to_string());
        lines.push("  день        матчи  DM   ADR  AVG  entry  часы  разминка".to_string());
        for day in &data.per_day {
            lines.push(format!(
                "  {:<11} {:>5} {:>4} {:>4.0} {:>4.1} {:>+5} {:>5.1} {}",
                day.day,
                day.matches,
                day.dm_kills,
                day.adr,
                day.avg_kills,
                day.entry_diff,
                day.net_hours,
                if day.full_warmup { "полная" } else { "нет" }
            ));
        }
    }
    if !data.mistakes.is_empty() {
        lines.push(String::new());
        lines.push("Топ ошибок:".to_string());
        for row in &data.mistakes {
            lines.push(format!(
                "  {:<20} {:>3} · исправлено {}",
                row.category, row.total, row.fixed
            ));
        }
    }
    lines.push(String::new());
    lines.push(format!("Фокус: {}", data.plan.weekly_focus));
    lines
        .into_iter()
        .chain(data.plan.notes.iter().map(|note| format!("· {note}")))
        .collect::<Vec<_>>()
        .join("\n")
}

fn short_outcome(raw: &str) -> &'static str {
    match crate::models::normalize_token(raw).as_str() {
        "победа" | "win" => "поб.",
        "поражение" | "loss" => "пор.",
        _ => "ничья",
    }
}

fn truncate(raw: &str, width: usize) -> String {
    let cleaned = raw.trim();
    if cleaned.chars().count() <= width {
        return cleaned.to_string();
    }
    cleaned.chars().take(width.saturating_sub(1)).collect::<String>() + "…"
}

// ---------------------------------------------------------------------------
// Markdown
// ---------------------------------------------------------------------------

fn markdown_report(analysis: &Analysis, plan: &CoachPlan, scope: ReportScope) -> String {
    match scope {
        ReportScope::Day => {
            let data = day_report_data(analysis, plan, analysis.today);
            markdown_day(&data, analysis, analysis.today)
        }
        _ => markdown_window(&window_report_data(analysis, plan, scope)),
    }
}

fn markdown_day(data: &DayReportData, analysis: &Analysis, day: NaiveDate) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# CS_GRIND_OS — день {} ({}), {}/{}\n\n",
        data.day,
        analysis.clock.day_label(day),
        data.challenge_day,
        data.challenge_days
    ));
    out.push_str("## Прогресс цикла\n\n");
    out.push_str("| Метрика | Значение |\n|---|---|\n");
    out.push_str(&format!(
        "| DM-киллы сегодня | {}/{} |\n",
        data.dm_kills_today, data.dm_target_today
    ));
    out.push_str(&format!(
        "| Всего DM | {}/{} ({:+.0} к графику) |\n",
        data.dm_total, data.dm_target_total, data.dm_delta as f64
    ));
    out.push_str(&format!("| Стрик | {} дн. |\n", data.streak_days));
    out.push_str(&format!(
        "| Прогноз закрытия | {} |\n",
        data.forecast_close.clone().unwrap_or_else(|| "—".to_string())
    ));
    out.push_str(&format!("| Матчей FACEIT | {} |\n", data.matches_today));
    out.push_str(&format!(
        "| Чистое время FACEIT | {} |\n",
        fmt_hms(data.faceit_net_seconds)
    ));
    out.push_str(&format!("| Паузы/поиск | {} мин |\n", data.faceit_pause_seconds / 60));
    out.push_str(&format!(
        "| Всего за день | {:.1} ч |\n",
        data.total_seconds as f64 / 3600.0
    ));
    out.push_str(&format!(
        "| Разминка до катки | {} киллов ({}) |\n\n",
        data.dm_before_first_match,
        if data.full_warmup { "полная" } else { "неполная" }
    ));
    out.push_str("## Показатели дня\n\n");
    out.push_str(&format!(
        "- AVG: **{:.1}**\n- K/D: **{:.2}**\n- ADR: **{:.0}**\n- HS%: **{:.0}%**\n- Entry Diff: **{:+}**\n- Entry Success: **{:.0}%**\n- Traded Death: **{:.0}%**\n- Multi-kill Impact: **{:.0}%**\n\n",
        data.avg_kills,
        data.kd,
        data.adr,
        data.hs_pct,
        data.entry_diff,
        data.entry_success_pct,
        data.traded_death_pct,
        data.multi_kill_impact
    ));
    if !data.matches.is_empty() {
        out.push_str("## Матчи\n\n");
        out.push_str("| Время | Карта | Счёт | Исход | K/D/A | ADR | HS | Multi | Entry | Эло | Статус |\n");
        out.push_str("|---|---|---|---|---|---|---|---|---|---|---|\n");
        for row in &data.matches {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {}/{}/{} | {:.0} | {} | {} | {:+} | {} | {} |\n",
                row.time,
                row.map,
                row.score,
                row.outcome,
                row.kills,
                row.deaths,
                row.assists,
                row.adr,
                row.hs,
                row.multi_kills,
                row.entry_diff,
                row.elo_delta
                    .map(|v| format!("{v:+}"))
                    .unwrap_or_else(|| "—".to_string()),
                row.state
            ));
        }
        out.push('\n');
    }
    if !data.sessions.is_empty() {
        out.push_str("## Сессии CYBERSHOKE\n\n");
        out.push_str("| Время | Мин | Режим | Карта | K/D | KPM | HS% | Тип |\n");
        out.push_str("|---|---|---|---|---|---|---|---|\n");
        for row in &data.sessions {
            out.push_str(&format!(
                "| {}–{} | {} | {} | {} | {}/{} | {:.2} | {:.0}% | {} |\n",
                row.start_local,
                row.end_local,
                row.minutes,
                row.mode,
                row.map,
                row.kills,
                row.deaths,
                row.kpm,
                row.hs_pct,
                row.classification
            ));
        }
        out.push('\n');
    }
    if !data.mistakes.is_empty() {
        out.push_str("## Ошибки (30 дней)\n\n");
        for row in &data.mistakes {
            out.push_str(&format!(
                "- `{}` — {} раз, исправлено {}\n",
                row.category, row.total, row.fixed
            ));
        }
        out.push('\n');
    }
    out.push_str("## План на следующую сессию\n\n");
    out.push_str(&format!(
        "- Задача: `{}` ({})\n- Упражнение: {}\n- Разминка: {} киллов, не дольше {} минут\n- Лимит каток: {}\n- Фокус недели: {}\n",
        data.plan.main_task,
        data.plan.task_ru,
        data.plan.drill,
        data.plan.warmup_kills,
        data.plan.warmup_max_minutes,
        data.plan.daily_match_limit,
        data.plan.weekly_focus
    ));
    if data.plan.anti_tilt {
        out.push_str(&format!(
            "- **Анти-тильт**: {}\n",
            data.plan.anti_tilt_reasons.join("; ")
        ));
    }
    out
}

fn markdown_window(data: &WindowReportData) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# CS_GRIND_OS — отчёт за {} ({} — {})\n\n",
        data.scope, data.from_day, data.to_day
    ));
    out.push_str("| Метрика | Значение |\n|---|---|\n");
    out.push_str(&format!("| Матчей | {} |\n", data.matches));
    out.push_str(&format!("| AVG | {:.1} |\n", data.avg_kills));
    out.push_str(&format!("| K/D | {:.2} |\n", data.kd));
    out.push_str(&format!("| KPR / DPR | {:.2} / {:.2} |\n", data.kpr, data.dpr));
    out.push_str(&format!("| ADR | {:.0} |\n", data.adr));
    out.push_str(&format!("| HS% | {:.0}% |\n", data.hs_pct));
    out.push_str(&format!("| Entry Diff | {:+} |\n", data.entry_diff));
    out.push_str(&format!(
        "| Entry Success | {:.0}% (EK {} / FD {}) |\n",
        data.entry_success_pct, data.entry_kills, data.first_deaths
    ));
    out.push_str(&format!(
        "| Entry Attempt | {:.0}% |\n",
        data.entry_attempt_pct
    ));
    out.push_str(&format!(
        "| Entry Kills/Round | {:.2} |\n",
        data.entry_kills_per_round
    ));
    out.push_str(&format!(
        "| Traded Death | {:.0}% |\n",
        data.traded_death_pct
    ));
    out.push_str(&format!(
        "| Multi-kill Impact | {:.0}% |\n",
        data.multi_kill_impact
    ));
    out.push_str(&format!("| Winrate | {:.0}% |\n", data.win_rate_pct));
    out.push_str(&format!("| DM-киллы | {} / {} |\n", data.dm_kills, data.dm_target));
    out.push_str(&format!(
        "| Время | FACEIT {:.1} ч + CYBERSHOKE {:.1} ч |\n\n",
        data.faceit_hours, data.cs_hours
    ));
    out.push_str(&format!(
        "**Разминка:** {} дней с полной (ADR {:.0}) против {} без неё (ADR {:.0}), Δ ADR {:+.0}\n\n",
        data.warmup.full_days,
        data.warmup.adr_full,
        data.warmup.no_warmup_days,
        data.warmup.adr_none,
        data.warmup.adr_delta
    ));
    out.push_str(&format!(
        "**T:** EK {} / FD {} (Success {:.0}%) · **CT:** EK {} / FD {} (Success {:.0}%) · Traded {:.0}%\n\n",
        data.entry_t.kills,
        data.entry_t.first_deaths,
        data.entry_t.success_pct,
        data.entry_ct.kills,
        data.entry_ct.first_deaths,
        data.entry_ct.success_pct,
        data.traded_death_pct
    ));
    if !data.per_day.is_empty() {
        out.push_str("| День | Матчи | DM | ADR | AVG | Entry | Часы | Разминка |\n|---|---|---|---|---|---|---|---|\n");
        for day in &data.per_day {
            out.push_str(&format!(
                "| {} | {} | {} | {:.0} | {:.1} | {:+} | {:.1} | {} |\n",
                day.day,
                day.matches,
                day.dm_kills,
                day.adr,
                day.avg_kills,
                day.entry_diff,
                day.net_hours,
                if day.full_warmup { "полная" } else { "нет" }
            ));
        }
        out.push('\n');
    }
    if !data.weapons.is_empty() {
        out.push_str("**Оружие:** ");
        out.push_str(
            &data
                .weapons
                .iter()
                .take(8)
                .map(|(weapon, kills)| format!("`{weapon}` {kills}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
        out.push_str("\n\n");
    }
    out.push_str(&format!("**Фокус:** {}\n", data.plan.weekly_focus));
    out
}

// ---------------------------------------------------------------------------
// JSON и CSV
// ---------------------------------------------------------------------------

fn json_report(analysis: &Analysis, plan: &CoachPlan, scope: ReportScope) -> AppResult<String> {
    match scope {
        ReportScope::Day => {
            let data = day_report_data(analysis, plan, analysis.today);
            Ok(serde_json::to_string_pretty(&data)?)
        }
        _ => {
            let data = window_report_data(analysis, plan, scope);
            Ok(serde_json::to_string_pretty(&data)?)
        }
    }
}

fn csv_report(analysis: &Analysis, plan: &CoachPlan, scope: ReportScope) -> AppResult<String> {
    match scope {
        ReportScope::Day => csv_day(day_report_data(analysis, plan, analysis.today)),
        _ => csv_window(window_report_data(analysis, plan, scope)),
    }
}

fn csv_day(data: DayReportData) -> AppResult<String> {
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record([
            "day",
            "challenge_day",
            "dm_kills_today",
            "dm_target_today",
            "dm_total",
            "dm_target_total",
            "dm_delta",
            "streak_days",
            "matches_today",
            "faceit_net_seconds",
            "faceit_pause_seconds",
            "cs_minutes",
            "total_seconds",
            "dm_before_first_match",
            "full_warmup",
            "avg_kills",
            "kd",
            "adr",
            "hs_pct",
            "entry_diff",
            "entry_success_pct",
            "traded_death_pct",
            "multi_kill_impact",
            "main_task",
            "daily_match_limit",
            "anti_tilt",
        ])
        .map_err(AppError::Csv)?;
    writer
        .write_record([
            data.day,
            data.challenge_day.to_string(),
            data.dm_kills_today.to_string(),
            data.dm_target_today.to_string(),
            data.dm_total.to_string(),
            data.dm_target_total.to_string(),
            data.dm_delta.to_string(),
            data.streak_days.to_string(),
            data.matches_today.to_string(),
            data.faceit_net_seconds.to_string(),
            data.faceit_pause_seconds.to_string(),
            data.cs_minutes.to_string(),
            data.total_seconds.to_string(),
            data.dm_before_first_match.to_string(),
            data.full_warmup.to_string(),
            fmt_f64(data.avg_kills, 2),
            fmt_f64(data.kd, 2),
            fmt_f64(data.adr, 1),
            fmt_f64(data.hs_pct, 1),
            data.entry_diff.to_string(),
            fmt_f64(data.entry_success_pct, 1),
            fmt_f64(data.traded_death_pct, 1),
            fmt_f64(data.multi_kill_impact, 1),
            data.plan.main_task,
            data.plan.daily_match_limit.to_string(),
            data.plan.anti_tilt.to_string(),
        ])
        .map_err(AppError::Csv)?;
    let bytes = writer
        .into_inner()
        .map_err(|err| AppError::internal(format!("не удалось собрать CSV: {err}")))?;
    String::from_utf8(bytes)
        .map_err(|err| AppError::internal(format!("CSV не UTF-8: {err}")))
}

fn csv_window(data: WindowReportData) -> AppResult<String> {
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record([
            "day",
            "matches",
            "dm_kills",
            "adr",
            "avg_kills",
            "entry_diff",
            "net_hours",
            "full_warmup",
        ])
        .map_err(AppError::Csv)?;
    for day in &data.per_day {
        writer
            .write_record([
                day.day.clone(),
                day.matches.to_string(),
                day.dm_kills.to_string(),
                fmt_f64(day.adr, 1),
                fmt_f64(day.avg_kills, 2),
                day.entry_diff.to_string(),
                fmt_f64(day.net_hours, 2),
                day.full_warmup.to_string(),
            ])
            .map_err(AppError::Csv)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|err| AppError::internal(format!("не удалось собрать CSV: {err}")))?;
    String::from_utf8(bytes)
        .map_err(|err| AppError::internal(format!("CSV не UTF-8: {err}")))
}

/// Собрать отчёт за конкретный день в нужном формате (используется `day --date`).
pub fn render_day(
    analysis: &Analysis,
    plan: &CoachPlan,
    day: NaiveDate,
    format: ReportFormat,
) -> AppResult<String> {
    let data = day_report_data(analysis, plan, day);
    match format {
        ReportFormat::Json => Ok(serde_json::to_string_pretty(&data)?),
        ReportFormat::Csv => csv_day(data),
        ReportFormat::Markdown => Ok(markdown_day(&data, analysis, day)),
        ReportFormat::Text => Ok(text_day(&data, analysis, day)),
    }
}

/// Данные профилей/экспорта для вкладки «Профили и отчёты».
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfilesReport {
    pub generated_at: String,
    pub timezone: String,
    pub day_boundary_hour: u32,
    pub profiles: Vec<ProfileReportRow>,
    pub backups: Vec<String>,
    pub sens_history: Vec<String>,
    pub schema_version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileReportRow {
    pub platform: String,
    pub handle: String,
    pub active: bool,
    pub url: String,
    pub steam_id: Option<String>,
}

/// Собрать отчёт по профилям (используется `export` и вкладкой TUI).
pub fn profiles_report(
    analysis: &Analysis,
    profiles: &[crate::models::Profile],
    backups: &[(chrono::DateTime<Utc>, String, String)],
    sens_history: &[SensEntry],
    schema_version: i64,
) -> ProfilesReport {
    ProfilesReport {
        generated_at: fmt_ts(Utc::now()),
        timezone: format!("{} ({})", analysis.clock.offset_label(), analysis.clock.boundary_hour),
        day_boundary_hour: analysis.clock.boundary_hour,
        profiles: profiles
            .iter()
            .map(|profile| ProfileReportRow {
                platform: profile.platform.as_str().to_string(),
                handle: profile.handle.clone(),
                active: profile.is_active,
                url: profile.url.clone(),
                steam_id: profile.steam_id.clone(),
            })
            .collect(),
        backups: backups
            .iter()
            .map(|(time, path, reason)| format!("{} · {} · {}", fmt_ts(*time), reason, path))
            .collect(),
        sens_history: sens_history
            .iter()
            .map(|entry| {
                format!(
                    "{}: DPI {} · sens {:.2} · eDPI {:.0}",
                    fmt_day(entry.game_day),
                    entry.dpi,
                    entry.sens,
                    entry.edpi
                )
            })
            .collect(),
        schema_version,
    }
}

/// Сохранить JSON-отчёт по профилям/окружению.
pub fn export_profiles_json(
    analysis: &Analysis,
    profiles: &[crate::models::Profile],
    backups: &[(chrono::DateTime<Utc>, String, String)],
    sens_history: &[SensEntry],
    schema_version: i64,
    dir: &Path,
) -> AppResult<PathBuf> {
    let report = profiles_report(analysis, profiles, backups, sens_history, schema_version);
    let content = serde_json::to_string_pretty(&report)?;
    write_file(dir, "cs_grind_profiles", "json", &content)
}

/// Разбор «длины наигрыша» в читаемый текст (для CLI `stats`).
pub fn playtime_impact_lines(analysis: &Analysis) -> Vec<String> {
    let mut day_views = Vec::new();
    let mut offset = 0;
    while offset < 30 {
        if let Some(day) = analysis
            .today
            .checked_sub_signed(chrono::Duration::days(offset))
        {
            day_views.push(analysis.day(day));
        }
        offset += 1;
    }
    let performance = daily_performance(&day_views, &analysis.sleep);
    let report = playtime_impact(&performance);
    let mut lines = Vec::new();
    for group in [&report.short, &report.medium, &report.long] {
        if group.days == 0 {
            continue;
        }
        lines.push(format!(
            "{}: дней {} · ADR {:.0} · просадка к последнему матчу {:+.0} · Entry Diff {:+.0}",
            group.label,
            group.days,
            group.adr_avg,
            group.adr_drop_avg,
            group.entry_diff_avg
        ));
    }
    if let Some(correlation) = report.sleep_adr_correlation {
        lines.push(format!(
            "корреляция сна и ADR: {:+.2} (сон в среднем {:.1} ч)",
            correlation,
            report.sleep_avg_minutes / 60.0
        ));
    } else {
        lines.push("корреляция сна и ADR: мало данных (нужно ≥3 дня со сном)".to_string());
    }
    lines.push(report.note);
    lines
}

/// Краткая строка для TUI-статуса.
pub fn compact_day_line(analysis: &Analysis) -> String {
    let view = analysis.today_view();
    format!(
        "DM {} / {} · катки {} · FACEIT {} · всего {}",
        view.totals.dm_kills,
        analysis.challenge.daily_target(),
        view.match_count(),
        fmt_minutes(view.totals.faceit.net_play_seconds / 60),
        fmt_minutes(view.totals.total_seconds / 60)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coach::build_plan;
    use crate::metrics::build_analysis;
    use crate::models::{
        parse_timestamp, Challenge, CsActivity, CsMode, EntryStats, FaceitMatch, GameClock,
        MatchOutcome, MatchState, Mistake, MistakeCategory, SensEntry, Side, SleepLog,
    };
    use chrono::{DateTime, Duration, Utc};

    fn dt(raw: &str) -> DateTime<Utc> {
        parse_timestamp(raw).expect("время")
    }

    fn match_at(id: &str, start: &str, kills: u32, deaths: u32, damage: u32) -> FaceitMatch {
        let started_at = dt(start);
        FaceitMatch {
            match_id: id.to_string(),
            started_at,
            finished_at: started_at + Duration::minutes(45),
            map: "Mirage".to_string(),
            side_start: Side::T,
            score: "13:9".to_string(),
            outcome: MatchOutcome::Win,
            kills,
            assists: 5,
            deaths,
            damage,
            rounds: 22,
            headshots: kills / 2,
            multi_2k: 2,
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

    fn activity_at(start: &str, minutes: i64, mode: CsMode, kills: u32) -> CsActivity {
        let started_at = dt(start);
        CsActivity {
            started_at,
            ended_at: started_at + Duration::minutes(minutes),
            mode,
            map: "de_mirage".to_string(),
            server: "eu-1".to_string(),
            kills,
            deaths: kills / 2,
            assists: 2,
            headshots: kills / 2,
            damage: kills * 90,
            weapon_kills: [
                ("ak47".to_string(), kills / 2),
                ("awp".to_string(), kills / 5),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn fixture() -> Analysis {
        let today = crate::models::parse_day("2026-01-10").expect("дата");
        let clock = GameClock::new(300, 4).unwrap();
        let matches = vec![
            match_at("1-a", "2026-01-10T12:00:00Z", 24, 15, 2600),
            match_at("1-b", "2026-01-10T13:00:00Z", 18, 17, 1900),
            match_at("1-c", "2026-01-09T12:00:00Z", 22, 16, 2300),
        ];
        let activities = vec![
            activity_at("2026-01-10T09:00:00Z", 45, CsMode::Dm, 260),
            activity_at("2026-01-10T15:00:00Z", 20, CsMode::Kz, 0),
            activity_at("2026-01-09T09:00:00Z", 30, CsMode::DmPro, 180),
        ];
        let sleep = vec![SleepLog {
            id: 1,
            game_day: today,
            bed_at: dt("2026-01-09T22:30:00Z"),
            wake_at: dt("2026-01-10T06:30:00Z"),
            duration_minutes: 480,
            wellbeing: 4,
            note: String::new(),
        }];
        let mistakes = vec![Mistake {
            id: 1,
            game_day: today,
            created_at: dt("2026-01-10T16:00:00Z"),
            category: MistakeCategory::DryPeek,
            map: "Mirage".to_string(),
            round_no: Some(4),
            tick: Some(12000),
            match_ref: "1-a".to_string(),
            note: String::new(),
            fixed: false,
        }];
        build_analysis(
            matches,
            activities,
            sleep,
            Vec::new(),
            mistakes,
            Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()),
            clock,
            30,
            today,
        )
    }

    fn fixture_plan(analysis: &Analysis) -> crate::coach::CoachPlan {
        build_plan(analysis, 5, 250, &[])
    }

    #[test]
    fn formats_parse() {
        assert_eq!(ReportFormat::parse("md").unwrap(), ReportFormat::Markdown);
        assert_eq!(ReportFormat::parse("json").unwrap(), ReportFormat::Json);
        assert!(ReportFormat::parse("pdf").is_err());
        assert_eq!(ReportScope::parse("week").unwrap(), ReportScope::Week);
        assert_eq!(ReportScope::parse("cycle").unwrap(), ReportScope::Cycle);
        assert!(ReportScope::parse("month").is_err());
    }

    #[test]
    fn day_report_text_contains_key_sections() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let text = build_report(&analysis, &plan, ReportScope::Day, ReportFormat::Text).unwrap();
        assert!(text.contains("CS_GRIND_OS"));
        assert!(text.contains("DM:"));
        assert!(text.contains("FACEIT:"));
        assert!(text.contains("Показатели:"));
        assert!(text.contains("Матчи:"));
        assert!(text.contains("Сессии CYBERSHOKE:"));
        assert!(text.contains("План на следующую сессию:"));
        assert!(text.contains("260/250"), "DM за день должен попасть в отчёт");
    }

    #[test]
    fn day_report_json_has_expected_fields() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let json = build_report(&analysis, &plan, ReportScope::Day, ReportFormat::Json).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["day"], "2026-01-10");
        assert_eq!(value["matches_today"], 2);
        assert_eq!(value["dm_kills_today"], 260);
        assert!(value["avg_kills"].as_f64().unwrap() > 0.0);
        assert!(value["plan"]["main_task"].is_string());
        assert!(value["sessions"].as_array().unwrap().len() >= 1);
    }

    #[test]
    fn day_report_markdown_has_tables() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let md = build_report(&analysis, &plan, ReportScope::Day, ReportFormat::Markdown).unwrap();
        assert!(md.starts_with("# CS_GRIND_OS"));
        assert!(md.contains("| Метрика | Значение |"));
        assert!(md.contains("| Время | Карта | Счёт |"));
    }

    #[test]
    fn day_report_csv_has_header_and_row() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let csv_text = build_report(&analysis, &plan, ReportScope::Day, ReportFormat::Csv).unwrap();
        let mut lines = csv_text.lines();
        let header = lines.next().unwrap();
        assert!(header.contains("dm_kills_today"));
        assert!(header.contains("main_task"));
        let row = lines.next().expect("строка данных");
        assert!(row.contains("2026-01-10"));
    }

    #[test]
    fn week_report_aggregates_seven_days() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let text = build_report(&analysis, &plan, ReportScope::Week, ReportFormat::Text).unwrap();
        assert!(text.contains("week"));
        assert!(text.contains("Матчей: 3"));
        assert!(text.contains("По дням:"));
        let json = build_report(&analysis, &plan, ReportScope::Week, ReportFormat::Json).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["matches"], 3);
        assert!(value["per_day"].as_array().unwrap().len() == 2);
    }

    #[test]
    fn last30_matches_scope_limits_matches() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let data = window_report_data(&analysis, &plan, ReportScope::Last30Matches);
        assert_eq!(data.matches, 3);
        assert!(data.entry_kills > 0);
        assert!(data.entry_ct.success_pct > 0.0);
    }

    #[test]
    fn cycle_report_covers_challenge() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let text = build_report(&analysis, &plan, ReportScope::Cycle, ReportFormat::Text).unwrap();
        assert!(text.contains("cycle"));
        assert!(text.contains("DM-киллов"));
    }

    #[test]
    fn weekly_checkin_numbers() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let checkin = weekly_checkin(&analysis, &plan);
        assert_eq!(checkin.matches, 3);
        assert_eq!(checkin.dm_kills, 440);
        assert_eq!(checkin.dm_target, 1750);
        assert_eq!(checkin.main_mistake, Some(("dry_peek".to_string(), 1)));
        assert_eq!(checkin.fixed_habits, 0);
        assert!(checkin.sleep_hours_avg.unwrap() > 7.9);
        let rendered = render_weekly_checkin(&checkin, false);
        assert!(rendered.contains("Недельный чек-ин"));
        assert!(rendered.contains("Фокус следующей недели"));
        let md = render_weekly_checkin(&checkin, true);
        assert!(md.starts_with("###"));
    }

    #[test]
    fn export_writes_file() {
        let analysis = fixture();
        let plan = fixture_plan(&analysis);
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "cs_grind_report_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let path = export_report(&analysis, &plan, ReportScope::Day, ReportFormat::Markdown, &dir).unwrap();
        assert!(path.exists());
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("CS_GRIND_OS"));
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("md"));

        let matches = analysis.last_matches(3);
        let csv_path = export_matches_csv(&matches, &dir).unwrap();
        assert!(csv_path.exists());
        let sessions = analysis.window_sessions(7);
        let sessions_path = export_sessions_csv(&sessions, &analysis.clock, &dir).unwrap();
        assert!(sessions_path.exists());
        let json_path = export_matches_json(&matches, &dir).unwrap();
        assert!(json_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playtime_impact_lines_are_human_readable() {
        let analysis = fixture();
        let lines = playtime_impact_lines(&analysis);
        assert!(!lines.is_empty());
        assert!(lines.iter().any(|line| line.contains("катк")) || lines.iter().any(|line| line.contains("катки")));
        assert!(compact_day_line(&analysis).contains("DM"));
    }

    #[test]
    fn profiles_report_lists_profiles_and_sens() {
        let analysis = fixture();
        let profile = crate::models::Profile {
            id: 1,
            platform: crate::models::Platform::Faceit,
            handle: "grinder".to_string(),
            url: "https://www.faceit.com/en/players/grinder/cs2".to_string(),
            steam_id: None,
            display_name: None,
            created_at: dt("2026-01-01T10:00:00Z"),
            is_active: true,
        };
        let sens = SensEntry::new(
            analysis.today,
            800,
            1.0,
            "эталон".to_string(),
            dt("2026-01-10T09:00:00Z"),
        )
        .unwrap();
        let report = profiles_report(&analysis, &[profile], &[], &[sens], 2);
        assert_eq!(report.profiles.len(), 1);
        assert!(report.profiles[0].active);
        assert_eq!(report.schema_version, 2);
        assert!(report.sens_history[0].contains("eDPI 800"));
        assert!(report.timezone.contains("UTC+05:00"));
    }
}
