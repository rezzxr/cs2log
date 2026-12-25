//! Детерминированный локальный движок рекомендаций.
//!
//! Никаких LLM и платных API: только правила по данным CYBERSHOKE + FACEIT.
//! Один и тот же набор данных всегда даёт один и тот же план — это важно,
//! чтобы можно было проверять прогресс и не зависеть от «настроения» модели.

use chrono::NaiveDate;

use crate::metrics::{
    compare_warmup_days, detect_slump, playtime_impact, tilt_signals, top_mistakes, Analysis,
    MatchAggregate, WarmupComparison,
};
use crate::models::{
    CoachTask, CsMode, MistakeCategory, SensEntry, FULL_WARMUP_KILLS,
};

/// План на следующую игровую сессию.
#[derive(Debug, Clone, PartialEq)]
pub struct CoachPlan {
    /// Одна главная задача на разминку из 250 киллов.
    pub main_task: CoachTask,
    pub task_reason: String,
    /// Конкретное упражнение под задачу.
    pub drill: String,
    /// Сколько DM-киллов отработать в разминке.
    pub warmup_kills: u32,
    /// Мягкий лимит длительности разминки (минуты).
    pub warmup_max_minutes: u32,
    /// Лимит каток на день.
    pub daily_match_limit: u32,
    pub anti_tilt: AntiTiltAdvice,
    pub sens: SensAdvice,
    /// Дополнительные заметки (что улучшилось, что просело).
    pub notes: Vec<String>,
    /// Фокус недели одной строкой (для TUI и недельного чек-ина).
    pub weekly_focus: String,
}

impl CoachPlan {
    /// Многострочный вывод для CLI (`cs_grind_os coach`).
    pub fn render(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "Главная задача разминки: {} — {}",
            self.main_task.as_str(),
            self.main_task.ru()
        ));
        lines.push(format!("Почему: {}", self.task_reason));
        lines.push(format!("Упражнение: {}", self.drill));
        lines.push(format!(
            "Разминка: {} киллов, не дольше {} минут",
            self.warmup_kills, self.warmup_max_minutes
        ));
        lines.push(format!("Лимит каток на сегодня: {}", self.daily_match_limit));
        if self.anti_tilt.active {
            lines.push("АНТИ-ТИЛЬТ: включён".to_string());
            for reason in &self.anti_tilt.reasons {
                lines.push(format!("  причина: {reason}"));
            }
            for action in &self.anti_tilt.actions {
                lines.push(format!("  действие: {action}"));
            }
        } else {
            lines.push("Анти-тильт: не требуется, состояние ровное".to_string());
        }
        lines.push(format!("Сенса: {}", self.sens.message));
        for note in &self.notes {
            lines.push(format!("· {note}"));
        }
        lines.push(format!("Фокус недели: {}", self.weekly_focus));
        lines.join("\n")
    }
}

/// Анти-тильт режим.
#[derive(Debug, Clone, PartialEq)]
pub struct AntiTiltAdvice {
    pub active: bool,
    pub reasons: Vec<String>,
    pub actions: Vec<String>,
}

impl AntiTiltAdvice {
    pub fn calm(limit: u32) -> Self {
        AntiTiltAdvice {
            active: false,
            reasons: Vec::new(),
            actions: vec![format!(
                "держать лимит {limit} каток и паузу 5–10 минут между ними"
            )],
        }
    }
}

/// Изменение сенсы за период.
#[derive(Debug, Clone, PartialEq)]
pub struct SensChange {
    pub day: NaiveDate,
    pub from_edpi: f64,
    pub to_edpi: f64,
}

impl SensChange {
    pub fn delta_pct(&self) -> f64 {
        if self.from_edpi.abs() < 1e-9 {
            0.0
        } else {
            (self.to_edpi - self.from_edpi) / self.from_edpi * 100.0
        }
    }
}

/// Проверка дисциплины сенсы за 30 дней.
#[derive(Debug, Clone, PartialEq)]
pub struct SensAdvice {
    pub ok: bool,
    pub current: Option<SensEntry>,
    pub changes: Vec<SensChange>,
    pub message: String,
}

/// Проверить историю сенсы: любое изменение eDPI за 30 дней — предупреждение.
pub fn sens_advice(history: &[SensEntry]) -> SensAdvice {
    if history.is_empty() {
        return SensAdvice {
            ok: true,
            current: None,
            changes: Vec::new(),
            message: "сенса не зафиксирована — зафиксируйте: `config set-sens <dpi> <sens>`".to_string(),
        };
    }
    let mut sorted = history.to_vec();
    sorted.sort_by_key(|entry| entry.game_day);
    let mut changes = Vec::new();
    for pair in sorted.windows(2) {
        let from = &pair[0];
        let to = &pair[1];
        if (from.edpi - to.edpi).abs() >= 0.5 {
            changes.push(SensChange {
                day: to.game_day,
                from_edpi: from.edpi,
                to_edpi: to.edpi,
            });
        }
    }
    let current = sorted.last().cloned();
    if changes.is_empty() {
        SensAdvice {
            ok: true,
            current,
            changes,
            message: format!(
                "eDPI стабильна ({:.0}) — не трогайте настройки до конца цикла",
                sorted[0].edpi
            ),
        }
    } else {
        let first = &sorted[0];
        let last = &sorted[sorted.len() - 1];
        SensAdvice {
            ok: false,
            current,
            changes: changes.clone(),
            message: format!(
                "eDPI менялась {} раз(а): с {:.0} на {:.0} ({:+.1}%) — верните эталон и не меняйте до конца цикла",
                changes.len(),
                first.edpi,
                last.edpi,
                if first.edpi.abs() > 1e-9 {
                    (last.edpi - first.edpi) / first.edpi * 100.0
                } else {
                    0.0
                }
            ),
        }
    }
}

/// Напоминание о паузе для глаз и кисти.
pub fn break_reminder(minutes_played: u32, threshold_minutes: u32) -> Option<String> {
    if threshold_minutes == 0 || minutes_played < threshold_minutes {
        return None;
    }
    let rounds = minutes_played / threshold_minutes;
    Some(format!(
        "Прошло {} ч {} мин игры (порог {} мин, напоминание №{rounds}). Пауза 5 минут: встать, размять кисть, посмотреть вдаль 20 секунд.",
        minutes_played / 60,
        minutes_played % 60,
        threshold_minutes
    ))
}

/// Построить план по данным аналитики и истории сенсы.
pub fn build_plan(
    analysis: &Analysis,
    daily_match_limit: u32,
    daily_dm_target: u32,
    sens_history: &[SensEntry],
) -> CoachPlan {
    let limit = daily_match_limit.clamp(1, 10);
    let last7 = analysis.window_matches(7);
    let prev7 = analysis.previous_window_matches(7);
    let last30 = analysis.last_matches(30);
    let baseline = if prev7.len() >= 5 {
        prev7.clone()
    } else {
        analysis.last_matches(60)
    };
    let week_agg = MatchAggregate::from_matches(&last7);
    let slump = detect_slump(&last30, &baseline, 30);

    // Дни за последние 14 дней — для сравнения разминки и влияния длины сессии.
    let mut day_views = Vec::new();
    for offset in 0..14 {
        if let Some(day) = analysis.today.checked_sub_signed(chrono::Duration::days(offset)) {
            day_views.push(analysis.day(day));
        }
    }
    day_views.reverse();
    let warmup = compare_warmup_days(&day_views);
    let performance = crate::metrics::daily_performance(&day_views, &analysis.sleep);
    let impact = playtime_impact(&performance);

    let mistakes = analysis.mistakes_window(7);
    let top = top_mistakes(&mistakes, 3);
    let (task, reason) = choose_task(analysis, &week_agg, &top, &slump.is_slump, &warmup);

    let (warmup_kills, warmup_max_minutes) = warmup_plan(&warmup, daily_dm_target, &analysis.sessions);
    let daily_limit = match_limit(limit, &impact, analysis);
    let anti_tilt = anti_tilt_advice(analysis, daily_limit);
    let sens = sens_advice(sens_history);

    let mut notes = Vec::new();
    if week_agg.matches > 0 {
        notes.push(format!(
            "7 дней: {} матчей, AVG {:.1}, ADR {:.0}, Entry Diff {:+}",
            week_agg.matches,
            week_agg.avg_kills(),
            week_agg.adr(),
            week_agg.entry_diff()
        ));
    } else {
        notes.push("за 7 дней нет матчей FACEIT — сначала разминка, потом катки".to_string());
    }
    if slump.is_slump {
        notes.push(format!("детектор спада: {}", slump.signals.join("; ")));
    }
    if warmup.full_days > 0 && warmup.no_days > 0 {
        notes.push(format!(
            "дни с разминкой 150+: ADR {:.0} против {:.0} без неё (Δ {:+.0})",
            warmup.full_warmup.adr(),
            warmup.no_warmup.adr(),
            warmup.adr_delta
        ));
    }
    if !top.is_empty() {
        notes.push(format!(
            "главная ошибка недели: {} ({} раз, исправлено {})",
            top[0].0.as_str(),
            top[0].1,
            top[0].2
        ));
    }
    if impact.long.days > 0 {
        notes.push(format!(
            "6+ каток: {} дней, просадка ADR к последнему матчу {:+.0}",
            impact.long.days, impact.long.adr_drop_avg
        ));
    }
    notes.push(format!(
        "прогресс DM: {}/{} ({:+.0} к графику), стрик {}",
        analysis.progress.total_kills,
        analysis.progress.target_kills,
        analysis.progress.delta_kills,
        analysis.progress.streak_days
    ));

    let weekly_focus = match top.first() {
        Some((category, _, _)) => format!(
            "{}: {} ({})",
            task.ru(),
            category.ru(),
            task.as_str()
        ),
        None => format!("{} — держать стабильность и не менять сенсу", task.ru()),
    };

    CoachPlan {
        main_task: task,
        task_reason: reason,
        drill: task.drill().to_string(),
        warmup_kills,
        warmup_max_minutes,
        daily_match_limit: daily_limit,
        anti_tilt,
        sens,
        notes,
        weekly_focus,
    }
}

fn choose_task(
    analysis: &Analysis,
    week_agg: &MatchAggregate,
    top_mistakes: &[(MistakeCategory, usize, usize)],
    is_slump: bool,
    warmup: &WarmupComparison,
) -> (CoachTask, String) {
    // 1. Повторяющаяся ошибка (2+ раза за неделю) — самый конкретный сигнал.
    if let Some((category, count, _)) = top_mistakes.iter().find(|(_, count, _)| *count >= 2) {
        return (
            category.coach_task(),
            format!(
                "ошибка «{}» повторилась {count} раз(а) за 7 дней",
                category.ru()
            ),
        );
    }
    // 2. AWP-сессии занимают заметную часть тренировок.
    let sniper_sessions = analysis
        .window_sessions(7)
        .iter()
        .filter(|s| s.mode == CsMode::Awp)
        .count();
    if sniper_sessions >= 2 {
        return (
            CoachTask::AwpFlick,
            format!("AWP-сессий за неделю: {sniper_sessions} — флик просит отдельной работы"),
        );
    }
    // 3. Низкий HS% при нормальном объёме киллов → спрей/спуск.
    if week_agg.matches >= 3 && week_agg.hs_pct() < 42.0 && week_agg.kills > 0 {
        return (
            CoachTask::SprayPullDown,
            format!(
                "HS% {:.0}% за 7 дней — спрей уходит выше цели",
                week_agg.hs_pct()
            ),
        );
    }
    // 4. Энтри-статистика: много первых смертей при малом числе энтри-убийств.
    let entry = week_agg.entry();
    if entry.attempts >= 10 && week_agg.entry_success_pct() < 45.0 {
        let task = if entry.first_deaths > entry.kills * 2 {
            CoachTask::CounterStrafe
        } else {
            CoachTask::FirstBullet
        };
        return (
            task,
            format!(
                "Entry Success {:.0}% при {} попытках — первый контакт проигрывается слишком часто",
                week_agg.entry_success_pct(),
                entry.attempts
            ),
        );
    }
    // 5. Спад: возвращаем базу (микро-корректировки) и меньше матчей.
    if is_slump {
        return (
            CoachTask::MicroAdjust,
            "детектор спада: показатели ниже базового уровня — возвращаем базу и снижаем объём"
                .to_string(),
        );
    }
    // 6. Мало движения в разминке — руки и посадка кисти.
    let movement_minutes: i64 = analysis
        .window_sessions(7)
        .iter()
        .filter(|s| s.mode.is_movement())
        .map(|s| s.duration_minutes())
        .sum();
    if movement_minutes < 20 {
        return (
            CoachTask::MovementKz,
            format!("KZ/Bhop/Surf за неделю: {movement_minutes} мин — мало для стабильности рук"),
        );
    }
    // 7. Разминка не помогает — работаем над первым выстрелом.
    if warmup.full_days > 0 && warmup.no_days > 0 && warmup.adr_delta < 0.0 {
        return (
            CoachTask::FirstBullet,
            "дни с разминкой не дают прироста ADR — переносим акцент на качество первого выстрела"
                .to_string(),
        );
    }
    (
        CoachTask::MicroAdjust,
        "нет выраженного провала: держим базу и микро-корректировки".to_string(),
    )
}

fn warmup_plan(
    warmup: &WarmupComparison,
    daily_dm_target: u32,
    sessions: &[crate::models::CsSession],
) -> (u32, u32) {
    let target = daily_dm_target.max(FULL_WARMUP_KILLS);
    // Средняя длительность DM-сессий «до катки» даёт реалистичный лимит времени.
    let pre_match: Vec<&crate::models::CsSession> = sessions
        .iter()
        .filter(|s| s.classification == crate::models::SessionClass::PreMatchWarmup)
        .collect();
    let avg_minutes = if pre_match.is_empty() {
        0.0
    } else {
        pre_match.iter().map(|s| s.duration_minutes() as f64).sum::<f64>()
            / pre_match.len() as f64
    };
    let mut max_minutes = if avg_minutes > 0.0 {
        (avg_minutes.round() as u32).clamp(20, 60)
    } else {
        35
    };
    let mut kills = target;
    if warmup.full_days >= 3 && warmup.no_days >= 3 {
        if warmup.adr_delta <= 0.0 {
            // Разминка не помогает — короче, но чище.
            kills = FULL_WARMUP_KILLS;
            max_minutes = max_minutes.min(25);
        } else {
            kills = target;
        }
    }
    (kills, max_minutes)
}

fn match_limit(
    configured: u32,
    impact: &crate::metrics::PlaytimeImpactReport,
    analysis: &Analysis,
) -> u32 {
    let mut limit = configured;
    if impact.long.days >= 2 && impact.long.adr_drop_avg > 6.0 {
        limit = limit.min(4);
    }
    if let Some(avg_sleep) = sleep_average(analysis) {
        if avg_sleep < 420.0 {
            limit = limit.min(4);
        }
    }
    limit.clamp(1, 10)
}

fn sleep_average(analysis: &Analysis) -> Option<f64> {
    let from = analysis
        .today
        .checked_sub_signed(chrono::Duration::days(6))
        .unwrap_or(analysis.today);
    let logs: Vec<&crate::models::SleepLog> = analysis
        .sleep
        .iter()
        .filter(|log| log.game_day >= from && log.game_day <= analysis.today)
        .collect();
    if logs.is_empty() {
        return None;
    }
    Some(logs.iter().map(|log| log.duration_minutes as f64).sum::<f64>() / logs.len() as f64)
}

fn anti_tilt_advice(analysis: &Analysis, daily_limit: u32) -> AntiTiltAdvice {
    let today = analysis.today_view();
    let matches_today = if today.matches.is_empty() {
        // Если сегодня ещё не играли — смотрим последний игровой день.
        analysis
            .daily_matches
            .iter()
            .next_back()
            .map(|(_, matches)| matches.clone())
            .unwrap_or_default()
    } else {
        today.matches.clone()
    };
    let signals = tilt_signals(&matches_today, daily_limit);
    if signals.is_empty() {
        return AntiTiltAdvice::calm(daily_limit);
    }
    AntiTiltAdvice {
        active: true,
        reasons: signals,
        actions: vec![
            "закрыть поиск каток на сегодня".to_string(),
            "добить спокойные 100 DM-киллов без спрея на счёт".to_string(),
            "5–10 минут паузы: вода, разминка кисти, взгляд вдаль".to_string(),
            "если тянет репикнуть — сначала 20 киллов в HSDM на первый выстрел".to_string(),
        ],
    }
}

/// Короткая строка-напоминание о целе дня (для TUI/CLI).
pub fn daily_goal_line(analysis: &Analysis, daily_dm_target: u32) -> String {
    let today = analysis
        .daily_dm
        .get(&analysis.today)
        .copied()
        .unwrap_or(0);
    let left = daily_dm_target.saturating_sub(today);
    if left == 0 {
        format!("цель дня закрыта: {today}/{daily_dm_target} DM-киллов")
    } else {
        format!("до цели дня: {left} DM-киллов ({today}/{daily_dm_target})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{build_analysis, Analysis};
    use crate::models::{
        parse_timestamp, Challenge, CsActivity, CsMode, EntryStats, FaceitMatch, GameClock,
        MatchOutcome, MatchState, Mistake, Side, SleepLog,
    };
    use chrono::{DateTime, Duration, Utc};

    fn dt(raw: &str) -> DateTime<Utc> {
        parse_timestamp(raw).expect("время")
    }

    fn fcm(
        id: &str,
        start: &str,
        kills: u32,
        deaths: u32,
        damage: u32,
        rounds: u32,
        state: MatchState,
    ) -> FaceitMatch {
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
            assists: 4,
            deaths,
            damage,
            rounds,
            headshots: kills / 3,
            multi_2k: 2,
            multi_3k: 0,
            multi_4k: 0,
            multi_5k: 0,
            entry_t: EntryStats::new(4, 1, 3, 1),
            entry_ct: EntryStats::default(),
            elo_before: Some(2000),
            elo_after: Some(2010),
            state,
            source: "import".to_string(),
        }
    }

    fn activity(start: &str, minutes: i64, mode: CsMode, kills: u32) -> CsActivity {
        let started_at = dt(start);
        CsActivity {
            started_at,
            ended_at: started_at + Duration::minutes(minutes),
            mode,
            map: "de_mirage".to_string(),
            server: "eu-1".to_string(),
            kills,
            deaths: kills / 2,
            assists: 0,
            headshots: kills / 3,
            damage: kills * 90,
            weapon_kills: Default::default(),
        }
    }

    fn analysis_with(
        matches: Vec<FaceitMatch>,
        activities: Vec<CsActivity>,
        sleep: Vec<SleepLog>,
        mistakes: Vec<Mistake>,
        today: &str,
    ) -> Analysis {
        let clock = GameClock::new(300, 4).unwrap();
        let today = crate::models::parse_day(today).expect("дата");
        build_analysis(
            matches,
            activities,
            sleep,
            Vec::new(),
            mistakes,
            Challenge::default_from(
                today.checked_sub_signed(Duration::days(10)).unwrap_or(today),
            ),
            clock,
            30,
            today,
        )
    }

    #[test]
    fn plan_without_data_is_calm_and_actionable() {
        let analysis = analysis_with(Vec::new(), Vec::new(), Vec::new(), Vec::new(), "2026-01-10");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert_eq!(plan.daily_match_limit, 5);
        assert!(!plan.anti_tilt.active);
        assert!(plan.warmup_kills >= 150);
        assert!(plan.render().contains("Главная задача разминки"));
        assert!(plan.sens.ok);
        assert!(plan.sens.message.contains("сенса не зафиксирована"));
    }

    #[test]
    fn repeated_mistake_drives_main_task() {
        let day = crate::models::parse_day("2026-01-09").expect("дата");
        let now = dt("2026-01-09T20:00:00Z");
        let mistakes: Vec<Mistake> = (0..3)
            .map(|index| Mistake {
                id: 0,
                game_day: day,
                created_at: now,
                category: MistakeCategory::SprayHigh,
                map: "Mirage".to_string(),
                round_no: Some(index + 1),
                tick: Some(1000 * index as i64),
                match_ref: "1-a".to_string(),
                note: String::new(),
                fixed: false,
            })
            .collect();
        let analysis = analysis_with(Vec::new(), Vec::new(), Vec::new(), mistakes, "2026-01-10");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert_eq!(plan.main_task, CoachTask::SprayPullDown);
        assert!(plan.task_reason.contains("spray_high"));
    }

    #[test]
    fn anti_tilt_triggers_on_two_negative_matches() {
        let matches = vec![
            fcm("1-a", "2026-01-10T12:00:00Z", 22, 12, 2400, 22, MatchState::Tilted),
            fcm("1-b", "2026-01-10T13:00:00Z", 18, 18, 1800, 22, MatchState::Tired),
        ];
        let analysis = analysis_with(matches, Vec::new(), Vec::new(), Vec::new(), "2026-01-10");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert!(plan.anti_tilt.active);
        assert!(plan
            .anti_tilt
            .actions
            .iter()
            .any(|action| action.contains("закрыть поиск")));
        assert!(plan
            .anti_tilt
            .actions
            .iter()
            .any(|action| action.contains("100 DM")));
        assert!(plan.render().contains("АНТИ-ТИЛЬТ: включён"));
    }

    #[test]
    fn over_limit_triggers_anti_tilt() {
        let matches: Vec<FaceitMatch> = (0..6)
            .map(|index| {
                fcm(
                    &format!("1-{index}"),
                    &format!("2026-01-10T{:02}:00:00Z", 10 + index),
                    20,
                    15,
                    2000,
                    22,
                    MatchState::Focused,
                )
            })
            .collect();
        let analysis = analysis_with(matches, Vec::new(), Vec::new(), Vec::new(), "2026-01-10");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert!(plan.anti_tilt.active);
        assert!(plan
            .anti_tilt
            .reasons
            .iter()
            .any(|reason| reason.contains("лимите 5")));
    }

    #[test]
    fn sens_discipline_detects_change() {
        let day1 = crate::models::parse_day("2026-01-05").expect("дата");
        let day2 = crate::models::parse_day("2026-01-08").expect("дата");
        let first = SensEntry::new(day1, 800, 1.0, String::new(), dt("2026-01-05T10:00:00Z")).unwrap();
        let second = SensEntry::new(day2, 800, 1.2, String::new(), dt("2026-01-08T10:00:00Z")).unwrap();
        let advice = sens_advice(&[first.clone(), second.clone()]);
        assert!(!advice.ok);
        assert_eq!(advice.changes.len(), 1);
        assert!(advice.changes[0].delta_pct() > 19.0);
        assert!(advice.message.contains("верните эталон"));

        let stable = sens_advice(&[first.clone(), SensEntry::new(day2, 800, 1.0, String::new(), dt("2026-01-08T10:00:00Z")).unwrap()]);
        assert!(stable.ok);
        assert!(stable.message.contains("стабильна"));
    }

    #[test]
    fn warmup_plan_uses_full_target_when_it_helps() {
        // 4 дня с разминкой (лучше) и 4 без неё.
        let mut matches = Vec::new();
        let mut activities = Vec::new();
        for index in 1..=4 {
            let day = format!("2026-01-{:02}", index);
            activities.push(activity(&format!("{day}T09:00:00Z"), 40, CsMode::Dm, 200));
            matches.push(fcm(
                &format!("good-{index}"),
                &format!("{day}T12:00:00Z"),
                25,
                14,
                2600,
                22,
                MatchState::Focused,
            ));
        }
        for index in 5..=8 {
            let day = format!("2026-01-{:02}", index);
            activities.push(activity(&format!("{day}T09:00:00Z"), 10, CsMode::Dm, 40));
            matches.push(fcm(
                &format!("bad-{index}"),
                &format!("{day}T12:00:00Z"),
                15,
                18,
                1600,
                22,
                MatchState::Focused,
            ));
        }
        let analysis = analysis_with(matches, activities, Vec::new(), Vec::new(), "2026-01-09");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert_eq!(plan.warmup_kills, 250);
        assert!(plan.warmup_max_minutes >= 20);
        assert!(plan
            .notes
            .iter()
            .any(|note| note.contains("дни с разминкой")));
    }

    #[test]
    fn sleep_debt_lowers_daily_limit() {
        let mut sleep = Vec::new();
        for index in 0..5 {
            let day = crate::models::parse_day(&format!("2026-01-{:02}", index + 5)).expect("дата");
            sleep.push(SleepLog {
                id: 0,
                game_day: day,
                bed_at: dt(&format!("2026-01-{:02}T23:00:00Z", index + 4)),
                wake_at: dt(&format!("2026-01-{:02}T05:00:00Z", index + 5)),
                duration_minutes: 360,
                wellbeing: 2,
                note: String::new(),
            });
        }
        let analysis = analysis_with(Vec::new(), Vec::new(), sleep, Vec::new(), "2026-01-10");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert_eq!(plan.daily_match_limit, 4);
    }

    #[test]
    fn break_reminder_fires_after_threshold() {
        assert!(break_reminder(120, 180).is_none());
        let text = break_reminder(180, 180).expect("напоминание");
        assert!(text.contains("3 ч 0 мин"));
        let second = break_reminder(365, 180).expect("напоминание");
        assert!(second.contains("напоминание №2"));
    }

    #[test]
    fn daily_goal_line_reports_leftover() {
        let mut activities = vec![activity("2026-01-10T09:00:00Z", 40, CsMode::Dm, 100)];
        activities.push(activity("2026-01-10T10:00:00Z", 40, CsMode::Kz, 0));
        let analysis = analysis_with(Vec::new(), activities, Vec::new(), Vec::new(), "2026-01-10");
        let line = daily_goal_line(&analysis, 250);
        assert!(line.contains("150"));
        assert!(line.contains("100/250"));
    }

    #[test]
    fn weekly_focus_mentions_task() {
        let analysis = analysis_with(Vec::new(), Vec::new(), Vec::new(), Vec::new(), "2026-01-10");
        let plan = build_plan(&analysis, 5, 250, &[]);
        assert!(!plan.weekly_focus.is_empty());
        assert!(plan.weekly_focus.contains(plan.main_task.ru()));
    }
}
