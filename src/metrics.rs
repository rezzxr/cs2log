//! Чистая математика приложения: без ввода-вывода, без сети и без БД.
//!
//! Всё, что здесь считается, детерминировано и покрыто модульными тестами:
//! нарезка сессий CYBERSHOKE по простою, классификация сессий относительно
//! матчей FACEIT, дневное чистое/общее время (с часовым поясом и границей
//! игрового дня), агрегаты `AVG`/`K/D`/`KPR`/`DPR`/`ADR`/`HS%`, энтри-метрики,
//! `Traded Death %`, `Multi-kill Impact`, детектор спада, влияние длины
//! наигрыша и сна, прогресс 30-дневного челленджа.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};

use crate::models::{
    CsActivity, CsMode, CsSession, DayTotals, EntryStats, FaceitDaySummary, FaceitMatch, GameClock,
    MatchOutcome, MatchState, Mistake, MistakeCategory, SessionClass, SleepLog, WarmupSample,
    Challenge, ChallengeProgress, FULL_WARMUP_KILLS,
};

/// Порог, ниже которого доля считается нулевой (защита от деления на ноль).
const EPS: f64 = 1e-9;

fn ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator.abs() < EPS || !denominator.is_finite() {
        0.0
    } else {
        numerator / denominator
    }
}

fn percent(part: f64, whole: f64) -> f64 {
    ratio(part, whole) * 100.0
}

// ---------------------------------------------------------------------------
// Агрегаты матчей FACEIT
// ---------------------------------------------------------------------------

/// Сводка по набору матчей. Все показатели — «за матч» или «за раунд»,
/// кроме явно названных процентов.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchAggregate {
    pub matches: usize,
    pub rounds: u32,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub damage: u32,
    pub headshots: u32,
    pub multi_2k: u32,
    pub multi_3k: u32,
    pub multi_4k: u32,
    pub multi_5k: u32,
    pub entry_t: EntryStats,
    pub entry_ct: EntryStats,
    pub wins: usize,
    pub losses: usize,
    pub draws: usize,
}

impl MatchAggregate {
    pub fn from_matches(matches: &[FaceitMatch]) -> Self {
        let mut agg = MatchAggregate::default();
        for m in matches {
            agg.accumulate(m);
        }
        agg
    }

    pub fn accumulate(&mut self, m: &FaceitMatch) {
        self.matches += 1;
        self.rounds = self.rounds.saturating_add(m.rounds);
        self.kills = self.kills.saturating_add(m.kills);
        self.deaths = self.deaths.saturating_add(m.deaths);
        self.assists = self.assists.saturating_add(m.assists);
        self.damage = self.damage.saturating_add(m.damage);
        self.headshots = self.headshots.saturating_add(m.headshots);
        self.multi_2k = self.multi_2k.saturating_add(m.multi_2k);
        self.multi_3k = self.multi_3k.saturating_add(m.multi_3k);
        self.multi_4k = self.multi_4k.saturating_add(m.multi_4k);
        self.multi_5k = self.multi_5k.saturating_add(m.multi_5k);
        self.entry_t.add(m.entry_t);
        self.entry_ct.add(m.entry_ct);
        match m.outcome {
            MatchOutcome::Win => self.wins += 1,
            MatchOutcome::Loss => self.losses += 1,
            MatchOutcome::Draw => self.draws += 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.matches == 0
    }

    /// `AVG` — среднее число киллов за матч (именно за матч, не за месяц).
    pub fn avg_kills(&self) -> f64 {
        ratio(self.kills as f64, self.matches as f64)
    }

    /// Средние смерти за матч.
    pub fn avg_deaths(&self) -> f64 {
        ratio(self.deaths as f64, self.matches as f64)
    }

    pub fn kd(&self) -> f64 {
        ratio(self.kills as f64, self.deaths as f64)
    }

    /// Киллы на раунд.
    pub fn kpr(&self) -> f64 {
        ratio(self.kills as f64, self.rounds as f64)
    }

    /// Смерти на раунд.
    pub fn dpr(&self) -> f64 {
        ratio(self.deaths as f64, self.rounds as f64)
    }

    /// Средний урон за раунд.
    pub fn adr(&self) -> f64 {
        ratio(self.damage as f64, self.rounds as f64)
    }

    /// Средний урон за матч.
    pub fn damage_per_match(&self) -> f64 {
        ratio(self.damage as f64, self.matches as f64)
    }

    /// Процент хедшотов от киллов.
    pub fn hs_pct(&self) -> f64 {
        percent(self.headshots as f64, self.kills as f64)
    }

    /// Суммарная энтри-статистика (T + CT).
    pub fn entry(&self) -> EntryStats {
        let mut total = self.entry_t;
        total.add(self.entry_ct);
        total
    }

    /// `Entry Diff` = энтри-убийства − первые смерти.
    pub fn entry_diff(&self) -> i64 {
        self.entry().diff()
    }

    /// `Entry Success %` = EK / (EK + FD).
    pub fn entry_success_pct(&self) -> f64 {
        let entry = self.entry();
        percent(
            entry.kills as f64,
            (entry.kills + entry.first_deaths) as f64,
        )
    }

    /// `Entry Attempt %` = попытки / раунды.
    pub fn entry_attempt_pct(&self) -> f64 {
        percent(self.entry().attempts as f64, self.rounds as f64)
    }

    /// `Entry Kills / Round`.
    pub fn entry_kills_per_round(&self) -> f64 {
        ratio(self.entry().kills as f64, self.rounds as f64)
    }

    /// `Traded Death %` = разменянные первые смерти / первые смерти.
    pub fn traded_death_pct(&self) -> f64 {
        let entry = self.entry();
        percent(entry.trades as f64, entry.first_deaths as f64)
    }

    /// `Multi-kill Impact` = доля раундов с 2k–5k.
    pub fn multi_kill_impact(&self) -> f64 {
        let multi = self
            .multi_2k
            .saturating_add(self.multi_3k)
            .saturating_add(self.multi_4k)
            .saturating_add(self.multi_5k);
        percent(multi as f64, self.rounds as f64)
    }

    pub fn win_rate_pct(&self) -> f64 {
        percent(self.wins as f64, self.matches as f64)
    }

    /// Полная энтри-статистика по стороне.
    pub fn entry_for(&self, side_t: bool) -> EntryStats {
        if side_t {
            self.entry_t
        } else {
            self.entry_ct
        }
    }

    /// Текстовый блок для отчётов.
    pub fn summary_line(&self) -> String {
        format!(
            "матчей {} | AVG {:.1} | K/D {:.2} | ADR {:.0} | HS% {:.0} | Entry Diff {} | Entry Success {:.0}%",
            self.matches,
            self.avg_kills(),
            self.kd(),
            self.adr(),
            self.hs_pct(),
            self.entry_diff(),
            self.entry_success_pct()
        )
    }
}

// ---------------------------------------------------------------------------
// Сессии CYBERSHOKE
// ---------------------------------------------------------------------------

/// Нарезать активности на сессии по порогу простоя и смене режима.
///
/// Сессия продолжается, пока разрыв между концом предыдущей активности и
/// началом следующей не превышает `idle_threshold_minutes` и режим не меняется.
pub fn build_cs_sessions(
    activities: &[CsActivity],
    idle_threshold_minutes: u32,
    clock: &GameClock,
) -> Vec<CsSession> {
    let mut sorted: Vec<CsActivity> = activities.to_vec();
    sorted.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let threshold = Duration::minutes(idle_threshold_minutes.max(1) as i64);
    let mut sessions: Vec<CsSession> = Vec::new();
    for activity in sorted {
        let joinable = match sessions.last() {
            Some(last) => {
                last.mode == activity.mode
                    && activity.started_at >= last.started_at
                    && activity.started_at - last.ended_at <= threshold
            }
            None => false,
        };
        if joinable {
            if let Some(last) = sessions.last_mut() {
                last.ended_at = last.ended_at.max(activity.ended_at);
                last.kills = last.kills.saturating_add(activity.kills);
                last.deaths = last.deaths.saturating_add(activity.deaths);
                last.assists = last.assists.saturating_add(activity.assists);
                last.headshots = last.headshots.saturating_add(activity.headshots);
                last.damage = last.damage.saturating_add(activity.damage);
                for (weapon, count) in activity.weapon_kills.iter() {
                    let entry = last.weapon_kills.entry(weapon.clone()).or_insert(0);
                    *entry = entry.saturating_add(*count);
                }
                if last.map.is_empty() && !activity.map.is_empty() {
                    last.map = activity.map.clone();
                }
                if last.server.is_empty() && !activity.server.is_empty() {
                    last.server = activity.server.clone();
                }
                last.activity_count += 1;
            }
        } else {
            sessions.push(CsSession {
                started_at: activity.started_at,
                ended_at: activity.ended_at,
                mode: activity.mode,
                map: activity.map.clone(),
                server: activity.server.clone(),
                kills: activity.kills,
                deaths: activity.deaths,
                assists: activity.assists,
                headshots: activity.headshots,
                damage: activity.damage,
                weapon_kills: activity.weapon_kills.clone(),
                activity_count: 1,
                classification: SessionClass::StandaloneGrind,
                game_day: clock.game_day(activity.started_at),
            });
        }
    }
    sessions
}

/// Классифицировать сессии относительно матчей FACEIT того же дня.
///
/// * `pre_match_warmup` — сессия закончилась до старта первой катки дня;
/// * `between_matches` — сессия целиком внутри окна «первая катка … последняя катка»;
/// * `post_match_cooldown` — сессия началась после конца последней катки;
/// * `standalone_grind` — каток в этот день нет.
pub fn classify_sessions(sessions: &mut [CsSession], matches: &[FaceitMatch]) {
    if matches.is_empty() {
        for session in sessions.iter_mut() {
            session.classification = SessionClass::StandaloneGrind;
        }
        return;
    }
    let mut first_start = matches[0].started_at;
    let mut last_end = matches[0].finished_at;
    for m in matches {
        if m.started_at < first_start {
            first_start = m.started_at;
        }
        if m.finished_at > last_end {
            last_end = m.finished_at;
        }
    }
    for session in sessions.iter_mut() {
        session.classification = if session.ended_at <= first_start {
            SessionClass::PreMatchWarmup
        } else if session.started_at <= first_start {
            // Разминка, захватившая старт первой катки.
            SessionClass::PreMatchWarmup
        } else if session.started_at >= last_end {
            SessionClass::PostMatchCooldown
        } else if session.ended_at >= last_end {
            SessionClass::PostMatchCooldown
        } else {
            SessionClass::BetweenMatches
        };
    }
}

/// DM-киллы, набранные до старта первой катки дня.
pub fn dm_kills_before_first_match(sessions: &[CsSession], first_match_start: Option<DateTime<Utc>>) -> u32 {
    let boundary = match first_match_start {
        Some(value) => value,
        None => return 0,
    };
    sessions
        .iter()
        .filter(|s| s.mode.counts_for_dm_target() && s.ended_at <= boundary)
        .map(|s| s.kills)
        .sum()
}

/// Суммарные DM-киллы сессий.
pub fn dm_kills_of(sessions: &[CsSession]) -> u32 {
    sessions
        .iter()
        .filter(|s| s.mode.counts_for_dm_target())
        .map(|s| s.kills)
        .sum()
}

/// Агрегаты по картам (для вкладки «Карты и энтри»): сортировка по числу матчей.
pub fn map_aggregates(matches: &[FaceitMatch]) -> Vec<(String, MatchAggregate)> {
    let mut per_map: BTreeMap<String, MatchAggregate> = BTreeMap::new();
    for m in matches {
        let key = if m.map.trim().is_empty() {
            "—".to_string()
        } else {
            m.map.clone()
        };
        per_map.entry(key).or_default().accumulate(m);
    }
    let mut rows: Vec<(String, MatchAggregate)> = per_map.into_iter().collect();
    rows.sort_by(|a, b| b.1.matches.cmp(&a.1.matches).then_with(|| a.0.cmp(&b.0)));
    rows
}

/// Киллы по режимам.
pub fn kills_by_mode(sessions: &[CsSession]) -> BTreeMap<CsMode, u32> {
    let mut result: BTreeMap<CsMode, u32> = BTreeMap::new();
    for session in sessions {
        let entry = result.entry(session.mode).or_insert(0);
        *entry = entry.saturating_add(session.kills);
    }
    result
}

/// Киллы по оружию за набор сессий.
pub fn weapon_totals(sessions: &[CsSession]) -> BTreeMap<String, u32> {
    let mut result: BTreeMap<String, u32> = BTreeMap::new();
    for session in sessions {
        for (weapon, count) in session.weapon_kills.iter() {
            let entry = result.entry(weapon.clone()).or_insert(0);
            *entry = entry.saturating_add(*count);
        }
    }
    result
}

/// KPM сессии (киллы в минуту).
pub fn session_kpm(session: &CsSession) -> f64 {
    let minutes = session.duration_minutes().max(1) as f64;
    ratio(session.kills as f64, minutes)
}

/// K/D сессии.
pub fn session_kd(session: &CsSession) -> f64 {
    ratio(session.kills as f64, session.deaths as f64)
}

/// HS% сессии.
pub fn session_hs_pct(session: &CsSession) -> f64 {
    percent(session.headshots as f64, session.kills as f64)
}

/// Суммарное время сессий CYBERSHOKE в секундах без двойного счёта.
pub fn cs_seconds(sessions: &[CsSession]) -> i64 {
    let intervals: Vec<(DateTime<Utc>, DateTime<Utc>)> = sessions
        .iter()
        .map(|s| (s.started_at, s.ended_at))
        .collect();
    merge_intervals(&intervals).0.iter().map(|(a, b)| (*b - *a).num_seconds().max(0)).sum()
}

// ---------------------------------------------------------------------------
// Дневное время FACEIT
// ---------------------------------------------------------------------------

/// Схлопнуть пересекающиеся интервалы.
///
/// Возвращает слияние и число «склеек» (сколько раз пришлось убрать пересечение).
pub fn merge_intervals(
    intervals: &[(DateTime<Utc>, DateTime<Utc>)],
) -> (Vec<(DateTime<Utc>, DateTime<Utc>)>, usize) {
    let mut sorted: Vec<(DateTime<Utc>, DateTime<Utc>)> = intervals
        .iter()
        .filter(|(start, end)| end > start)
        .copied()
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    let mut overlaps = 0usize;
    for (start, end) in sorted {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                overlaps += 1;
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => merged.push((start, end)),
        }
    }
    (merged, overlaps)
}

/// Дневная сводка FACEIT: чистое время, окно сессии, паузы.
pub fn faceit_day_summary(day: NaiveDate, matches: &[FaceitMatch]) -> FaceitDaySummary {
    if matches.is_empty() {
        return FaceitDaySummary::empty(day);
    }
    let intervals: Vec<(DateTime<Utc>, DateTime<Utc>)> = matches
        .iter()
        .map(|m| (m.started_at, m.finished_at))
        .collect();
    let (merged, overlaps) = merge_intervals(&intervals);
    let mut net_seconds = 0i64;
    for (start, end) in merged.iter() {
        net_seconds += (*end - *start).num_seconds().clamp(0, 24 * 3600);
    }
    let first_start = matches.iter().map(|m| m.started_at).min();
    let last_end = matches.iter().map(|m| m.finished_at).max();
    let span = match (first_start, last_end) {
        (Some(start), Some(end)) => (end - start).num_seconds().max(0),
        _ => 0,
    };
    FaceitDaySummary {
        day,
        match_count: matches.len(),
        net_play_seconds: net_seconds,
        session_span_seconds: span,
        pause_seconds: (span - net_seconds).max(0),
        first_start,
        last_end,
        overlaps_fixed: overlaps,
    }
}

/// Итоги дня: FACEIT + CYBERSHOKE.
pub fn day_totals(day: NaiveDate, matches: &[FaceitMatch], sessions: &[CsSession]) -> DayTotals {
    let faceit = faceit_day_summary(day, matches);
    let mut intervals: Vec<(DateTime<Utc>, DateTime<Utc>)> = matches
        .iter()
        .map(|m| (m.started_at, m.finished_at))
        .collect();
    for session in sessions {
        intervals.push((session.started_at, session.ended_at));
    }
    let (merged, _) = merge_intervals(&intervals);
    let total_seconds: i64 = merged
        .iter()
        .map(|(start, end)| (*end - *start).num_seconds().max(0))
        .sum();
    let first_match_start = matches.iter().map(|m| m.started_at).min();
    let dm_before = dm_kills_before_first_match(sessions, first_match_start);
    DayTotals {
        day,
        faceit,
        cs_minutes: cs_seconds(sessions) / 60,
        dm_kills: dm_kills_of(sessions),
        total_seconds,
        dm_kills_before_first_match: dm_before,
        has_full_warmup: dm_before >= FULL_WARMUP_KILLS,
    }
}

/// Группировка матчей по игровым дням.
pub fn group_matches_by_day(
    matches: &[FaceitMatch],
    clock: &GameClock,
) -> BTreeMap<NaiveDate, Vec<FaceitMatch>> {
    let mut result: BTreeMap<NaiveDate, Vec<FaceitMatch>> = BTreeMap::new();
    for m in matches {
        result.entry(clock.game_day(m.started_at)).or_default().push(m.clone());
    }
    for group in result.values_mut() {
        group.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    }
    result
}

/// Сгруппировать сессии по игровым дням.
pub fn group_sessions_by_day(sessions: &[CsSession]) -> BTreeMap<NaiveDate, Vec<CsSession>> {
    let mut result: BTreeMap<NaiveDate, Vec<CsSession>> = BTreeMap::new();
    for session in sessions {
        result.entry(session.game_day).or_default().push(session.clone());
    }
    for group in result.values_mut() {
        group.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    }
    result
}

// ---------------------------------------------------------------------------
// Полная аналитика (снимок состояния)
// ---------------------------------------------------------------------------

/// Дневной срез: матчи, сессии, агрегаты и время.
#[derive(Debug, Clone, PartialEq)]
pub struct DayView {
    pub day: NaiveDate,
    pub matches: Vec<FaceitMatch>,
    pub sessions: Vec<CsSession>,
    pub aggregate: MatchAggregate,
    pub totals: DayTotals,
}

impl DayView {
    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    pub fn over_limit(&self, limit: u32) -> bool {
        self.matches.len() > limit as usize
    }
}

/// Полный снимок аналитики, из которого строятся TUI и отчёты.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub clock: GameClock,
    pub today: NaiveDate,
    pub idle_threshold_minutes: u32,
    pub matches: Vec<FaceitMatch>,
    pub activities: Vec<CsActivity>,
    pub sessions: Vec<CsSession>,
    pub sleep: Vec<SleepLog>,
    pub warmups: Vec<WarmupSample>,
    pub mistakes: Vec<Mistake>,
    pub challenge: Challenge,
    pub daily_dm: BTreeMap<NaiveDate, u32>,
    pub progress: ChallengeProgress,
    pub daily_matches: BTreeMap<NaiveDate, Vec<FaceitMatch>>,
    pub daily_sessions: BTreeMap<NaiveDate, Vec<CsSession>>,
}

/// Собрать аналитику из уже загруженных данных.
#[allow(clippy::too_many_arguments)]
pub fn build_analysis(
    mut matches: Vec<FaceitMatch>,
    activities: Vec<CsActivity>,
    sleep: Vec<SleepLog>,
    warmups: Vec<WarmupSample>,
    mistakes: Vec<Mistake>,
    challenge: Challenge,
    clock: GameClock,
    idle_threshold_minutes: u32,
    today: NaiveDate,
) -> Analysis {
    matches.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let mut sessions = build_cs_sessions(&activities, idle_threshold_minutes, &clock);
    // Классификация выполняется по дню каждой сессии.
    let daily_matches = group_matches_by_day(&matches, &clock);
    for session in sessions.iter_mut() {
        let day_matches = daily_matches.get(&session.game_day);
        match day_matches {
            Some(group) => {
                let mut single = [session.clone()];
                classify_sessions(&mut single, group);
                session.classification = single[0].classification;
            }
            None => session.classification = SessionClass::StandaloneGrind,
        }
    }
    sessions.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let daily_sessions = group_sessions_by_day(&sessions);
    let daily_dm: BTreeMap<NaiveDate, u32> = daily_sessions
        .iter()
        .map(|(day, group)| (*day, dm_kills_of(group)))
        .collect();
    let progress = challenge_progress(&challenge, &daily_dm, today);
    Analysis {
        clock,
        today,
        idle_threshold_minutes,
        matches,
        activities,
        sessions,
        sleep,
        warmups,
        mistakes,
        challenge,
        daily_dm,
        progress,
        daily_matches,
        daily_sessions,
    }
}

impl Analysis {
    /// Дневной срез для конкретной даты.
    pub fn day(&self, day: NaiveDate) -> DayView {
        let matches = self.daily_matches.get(&day).cloned().unwrap_or_default();
        let sessions = self.daily_sessions.get(&day).cloned().unwrap_or_default();
        let aggregate = MatchAggregate::from_matches(&matches);
        let totals = day_totals(day, &matches, &sessions);
        DayView {
            day,
            matches,
            sessions,
            aggregate,
            totals,
        }
    }

    pub fn today_view(&self) -> DayView {
        self.day(self.today)
    }

    /// Матчи за последние `days` календарных игровых дней (включая сегодня).
    pub fn window_matches(&self, days: i64) -> Vec<FaceitMatch> {
        let from = self
            .today
            .checked_sub_signed(Duration::days(days.max(1) - 1))
            .unwrap_or(self.today);
        self.matches
            .iter()
            .filter(|m| {
                let day = self.clock.game_day(m.started_at);
                day >= from && day <= self.today
            })
            .cloned()
            .collect()
    }

    /// Матчи за предыдущее окно (для сравнения «7 дней против 7 дней»).
    pub fn previous_window_matches(&self, days: i64) -> Vec<FaceitMatch> {
        let days = days.max(1);
        let to = self
            .today
            .checked_sub_signed(Duration::days(days))
            .unwrap_or(self.today);
        let from = to.checked_sub_signed(Duration::days(days - 1)).unwrap_or(to);
        self.matches
            .iter()
            .filter(|m| {
                let day = self.clock.game_day(m.started_at);
                day >= from && day <= to
            })
            .cloned()
            .collect()
    }

    /// Последние `n` матчей.
    pub fn last_matches(&self, n: usize) -> Vec<FaceitMatch> {
        if n == 0 || self.matches.is_empty() {
            return Vec::new();
        }
        let start = self.matches.len().saturating_sub(n);
        self.matches[start..].to_vec()
    }

    /// Сессии CYBERSHOKE за последние `days` дней.
    pub fn window_sessions(&self, days: i64) -> Vec<CsSession> {
        let from = self
            .today
            .checked_sub_signed(Duration::days(days.max(1) - 1))
            .unwrap_or(self.today);
        self.sessions
            .iter()
            .filter(|s| s.game_day >= from && s.game_day <= self.today)
            .cloned()
            .collect()
    }

    /// DM-киллы за последние `days` игровых дней.
    pub fn dm_kills_window(&self, days: i64) -> u32 {
        self.window_sessions(days).iter().filter(|s| s.mode.counts_for_dm_target()).map(|s| s.kills).sum()
    }

    /// Матчи за весь цикл челленджа.
    pub fn challenge_matches(&self) -> Vec<FaceitMatch> {
        let start = self.challenge.started_on;
        let end = self.challenge.end_day();
        self.matches
            .iter()
            .filter(|m| {
                let day = self.clock.game_day(m.started_at);
                day >= start && day <= end
            })
            .cloned()
            .collect()
    }

    /// Спред сон/результат: только дни, где есть и сон, и матчи.
    pub fn sleep_minutes(&self, day: NaiveDate) -> Option<i64> {
        self.sleep
            .iter()
            .find(|s| s.game_day == day)
            .map(|s| s.duration_minutes)
    }

    /// Ручная корректировка разминки дня (если есть).
    pub fn manual_warmup(&self, day: NaiveDate) -> Option<&WarmupSample> {
        self.warmups
            .iter()
            .find(|w| w.game_day == day && w.source == crate::models::WarmupSource::Manual)
    }

    /// Ошибки за последние `days` дней.
    pub fn mistakes_window(&self, days: i64) -> Vec<Mistake> {
        let from = self
            .today
            .checked_sub_signed(Duration::days(days.max(1) - 1))
            .unwrap_or(self.today);
        self.mistakes
            .iter()
            .filter(|m| m.game_day >= from && m.game_day <= self.today)
            .cloned()
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Разминка: сравнение дней
// ---------------------------------------------------------------------------

/// Сравнение дней с полной разминкой (150+ DM-киллов до первой катки) и без неё.
#[derive(Debug, Clone, PartialEq)]
pub struct WarmupComparison {
    pub full_warmup: MatchAggregate,
    pub no_warmup: MatchAggregate,
    pub full_days: usize,
    pub no_days: usize,
    pub avg_delta: f64,
    pub adr_delta: f64,
    pub hs_delta: f64,
    pub entry_diff_delta: f64,
}

/// Сравнить дни по признаку «была ли полная разминка».
pub fn compare_warmup_days(days: &[DayView]) -> WarmupComparison {
    let mut full = MatchAggregate::default();
    let mut none = MatchAggregate::default();
    let mut full_days = 0usize;
    let mut no_days = 0usize;
    for day in days {
        if day.matches.is_empty() {
            continue;
        }
        if day.totals.has_full_warmup {
            full_days += 1;
            for m in &day.matches {
                full.accumulate(m);
            }
        } else {
            no_days += 1;
            for m in &day.matches {
                none.accumulate(m);
            }
        }
    }
    WarmupComparison {
        avg_delta: full.avg_kills() - none.avg_kills(),
        adr_delta: full.adr() - none.adr(),
        hs_delta: full.hs_pct() - none.hs_pct(),
        entry_diff_delta: (full.entry_diff() as f64 / full.matches.max(1) as f64)
            - (none.entry_diff() as f64 / none.matches.max(1) as f64),
        full_warmup: full,
        no_warmup: none,
        full_days,
        no_days,
    }
}

// ---------------------------------------------------------------------------
// Детектор спада
// ---------------------------------------------------------------------------

/// Отчёт детектора циклического спада.
#[derive(Debug, Clone, PartialEq)]
pub struct SlumpReport {
    pub window_size: usize,
    pub baseline_size: usize,
    pub recent_avg: f64,
    pub baseline_avg: f64,
    pub recent_adr: f64,
    pub baseline_adr: f64,
    pub avg_ratio: f64,
    pub adr_ratio: f64,
    pub is_slump: bool,
    pub signals: Vec<String>,
}

/// Детектор спада: сравнивает окно с базовым уровнем по `AVG` и `ADR`.
///
/// Порог: падение `AVG` более чем на 15% **или** падение `ADR` более чем на 12%.
pub fn detect_slump(window: &[FaceitMatch], baseline: &[FaceitMatch], window_size: usize) -> SlumpReport {
    let recent = MatchAggregate::from_matches(window);
    let base = MatchAggregate::from_matches(baseline);
    let recent_avg = recent.avg_kills();
    let baseline_avg = base.avg_kills();
    let recent_adr = recent.adr();
    let baseline_adr = base.adr();
    let avg_ratio = ratio(recent_avg, baseline_avg);
    let adr_ratio = ratio(recent_adr, baseline_adr);
    let mut signals = Vec::new();
    let enough_data = recent.matches >= 5 && base.matches >= 10;
    let mut is_slump = false;
    if enough_data {
        if avg_ratio < 0.85 && baseline_avg > 0.0 {
            is_slump = true;
            signals.push(format!(
                "AVG упал до {:.1} (−{:.0}% к базе {:.1})",
                recent_avg,
                (1.0 - avg_ratio) * 100.0,
                baseline_avg
            ));
        }
        if adr_ratio < 0.88 && baseline_adr > 0.0 {
            is_slump = true;
            signals.push(format!(
                "ADR упал до {:.0} (−{:.0}% к базе {:.0})",
                recent_adr,
                (1.0 - adr_ratio) * 100.0,
                baseline_adr
            ));
        }
        if recent.entry_diff() < 0 && base.entry_diff() >= 0 {
            signals.push(format!(
                "Entry Diff ушёл в минус ({})",
                recent.entry_diff()
            ));
        }
    } else {
        signals.push(format!(
            "мало данных для вывода: в окне {} матчей, в базе {} (нужно ≥5 и ≥10)",
            recent.matches, base.matches
        ));
    }
    SlumpReport {
        window_size,
        baseline_size: base.matches,
        recent_avg,
        baseline_avg,
        recent_adr,
        baseline_adr,
        avg_ratio,
        adr_ratio,
        is_slump,
        signals,
    }
}

// ---------------------------------------------------------------------------
// Влияние длины наигрыша и сна
// ---------------------------------------------------------------------------

/// Показатели одного дня для корреляций.
#[derive(Debug, Clone, PartialEq)]
pub struct DayPerformance {
    pub day: NaiveDate,
    pub match_count: usize,
    pub net_seconds: i64,
    pub sleep_minutes: Option<i64>,
    pub adr_avg: f64,
    pub last_match_adr: Option<f64>,
    /// Падение ADR к последнему матчу дня (положительное = просадка).
    pub adr_drop: f64,
    pub avg_kills: f64,
    pub entry_diff: i64,
}

/// Посчитать показатели по дням.
pub fn daily_performance(days: &[DayView], sleep: &[SleepLog]) -> Vec<DayPerformance> {
    let mut result = Vec::new();
    for day in days {
        if day.matches.is_empty() {
            continue;
        }
        let aggregate = MatchAggregate::from_matches(&day.matches);
        let last = day.matches.last();
        let last_match_adr = last.map(|m| {
            let agg = MatchAggregate::from_matches(std::slice::from_ref(m));
            agg.adr()
        });
        let sleep_minutes = sleep
            .iter()
            .find(|s| s.game_day == day.day)
            .map(|s| s.duration_minutes);
        result.push(DayPerformance {
            day: day.day,
            match_count: day.matches.len(),
            net_seconds: day.totals.faceit.net_play_seconds,
            sleep_minutes,
            adr_avg: aggregate.adr(),
            last_match_adr,
            adr_drop: match last_match_adr {
                Some(last_adr) => aggregate.adr() - last_adr,
                None => 0.0,
            },
            avg_kills: aggregate.avg_kills(),
            entry_diff: aggregate.entry_diff(),
        });
    }
    result
}

/// Групповая статистика по числу матчей в день.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupStat {
    pub label: &'static str,
    pub days: usize,
    pub avg_matches: f64,
    pub avg_hours: f64,
    pub adr_avg: f64,
    pub adr_drop_avg: f64,
    pub entry_diff_avg: f64,
    pub avg_kills: f64,
}

impl GroupStat {
    fn empty(label: &'static str) -> Self {
        GroupStat {
            label,
            days: 0,
            avg_matches: 0.0,
            avg_hours: 0.0,
            adr_avg: 0.0,
            adr_drop_avg: 0.0,
            entry_diff_avg: 0.0,
            avg_kills: 0.0,
        }
    }

    fn from_days(label: &'static str, days: &[&DayPerformance]) -> Self {
        if days.is_empty() {
            return GroupStat::empty(label);
        }
        let count = days.len() as f64;
        GroupStat {
            label,
            days: days.len(),
            avg_matches: days.iter().map(|d| d.match_count as f64).sum::<f64>() / count,
            avg_hours: days.iter().map(|d| d.net_seconds as f64 / 3600.0).sum::<f64>() / count,
            adr_avg: days.iter().map(|d| d.adr_avg).sum::<f64>() / count,
            adr_drop_avg: days.iter().map(|d| d.adr_drop).sum::<f64>() / count,
            entry_diff_avg: days.iter().map(|d| d.entry_diff as f64).sum::<f64>() / count,
            avg_kills: days.iter().map(|d| d.avg_kills).sum::<f64>() / count,
        }
    }
}

/// Отчёт «длина наигрыша → качество» + связь сна и результатов.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaytimeImpactReport {
    pub short: GroupStat,
    pub medium: GroupStat,
    pub long: GroupStat,
    pub sleep_adr_correlation: Option<f64>,
    pub sleep_entry_correlation: Option<f64>,
    pub sleep_avg_minutes: f64,
    pub note: String,
}

/// Разложить дни по группам 1–3 / 4–5 / 6+ матчей и посчитать корреляцию со сном.
pub fn playtime_impact(performance: &[DayPerformance]) -> PlaytimeImpactReport {
    let short: Vec<&DayPerformance> = performance
        .iter()
        .filter(|d| (1..=3).contains(&d.match_count))
        .collect();
    let medium: Vec<&DayPerformance> = performance
        .iter()
        .filter(|d| (4..=5).contains(&d.match_count))
        .collect();
    let long: Vec<&DayPerformance> = performance
        .iter()
        .filter(|d| d.match_count >= 6)
        .collect();
    let sleep_days: Vec<&DayPerformance> = performance
        .iter()
        .filter(|d| d.sleep_minutes.is_some())
        .collect();
    let sleep_values: Vec<f64> = sleep_days
        .iter()
        .filter_map(|d| d.sleep_minutes.map(|m| m as f64))
        .collect();
    let adr_values: Vec<f64> = sleep_days.iter().map(|d| d.adr_avg).collect();
    let entry_values: Vec<f64> = sleep_days.iter().map(|d| d.entry_diff as f64).collect();
    let sleep_avg_minutes = if sleep_values.is_empty() {
        0.0
    } else {
        sleep_values.iter().sum::<f64>() / sleep_values.len() as f64
    };
    let note = if performance.len() < 5 {
        "мало дней с катками: выводы о длине наигрыша предварительные".to_string()
    } else if long.len() >= 2 && long.iter().map(|d| d.adr_drop_avg).sum::<f64>() / long.len() as f64
        > 6.0
    {
        "6+ катчей в день дают заметную просадку ADR к последнему матчу — ставьте лимит 5".to_string()
    } else {
        "длинные дни не показывают системной просадки — следите за сном".to_string()
    };
    PlaytimeImpactReport {
        short: GroupStat::from_days("1–3 катки", &short),
        medium: GroupStat::from_days("4–5 каток", &medium),
        long: GroupStat::from_days("6+ каток", &long),
        sleep_adr_correlation: pearson(&sleep_values, &adr_values),
        sleep_entry_correlation: pearson(&sleep_values, &entry_values),
        sleep_avg_minutes,
        note,
    }
}

/// Коэффициент корреляции Пирсона (None, если данных мало или разброса нет).
pub fn pearson(xs: &[f64], ys: &[f64]) -> Option<f64> {
    if xs.len() != ys.len() || xs.len() < 3 {
        return None;
    }
    let n = xs.len() as f64;
    let mean_x = xs.iter().sum::<f64>() / n;
    let mean_y = ys.iter().sum::<f64>() / n;
    let mut cov = 0.0;
    let mut var_x = 0.0;
    let mut var_y = 0.0;
    for (x, y) in xs.iter().zip(ys.iter()) {
        let dx = x - mean_x;
        let dy = y - mean_y;
        cov += dx * dy;
        var_x += dx * dx;
        var_y += dy * dy;
    }
    if var_x.abs() < EPS || var_y.abs() < EPS {
        return None;
    }
    Some(cov / (var_x.sqrt() * var_y.sqrt()))
}

// ---------------------------------------------------------------------------
// Челлендж 30 дней
// ---------------------------------------------------------------------------

/// Ключ ISO-недели для «1 день отдыха в неделю».
fn iso_week_key(day: NaiveDate) -> (i32, u32) {
    let week = day.iso_week();
    (week.year(), week.week())
}

/// Прогресс челленджа: цель, стрик (с 1 днём отдыха в неделю), прогноз.
pub fn challenge_progress(
    challenge: &Challenge,
    daily_dm: &BTreeMap<NaiveDate, u32>,
    today: NaiveDate,
) -> ChallengeProgress {
    let start = challenge.started_on;
    let end = challenge.end_day();
    let daily_target = challenge.daily_target().max(1);
    let clamped_today = if today < start { start } else if today > end { end } else { today };
    let elapsed_days = ((clamped_today - start).num_days() + 1).clamp(0, challenge.days as i64) as u32;
    let mut total_kills: u32 = 0;
    let mut cursor = start;
    while cursor <= clamped_today {
        if let Some(kills) = daily_dm.get(&cursor) {
            total_kills = total_kills.saturating_add(*kills);
        }
        match cursor.checked_add_signed(Duration::days(1)) {
            Some(next) => cursor = next,
            None => break,
        }
    }
    let expected_kills = daily_target.saturating_mul(elapsed_days);
    let delta_kills = total_kills as i64 - expected_kills as i64;

    // Стрик: идём назад от сегодня; 1 день отдыха в неделю не ломает серию.
    let mut streak: u32 = 0;
    let mut perfect_days: u32 = 0;
    let mut rest_days_used: u32 = 0;
    let mut used_rest_weeks: BTreeSet<(i32, u32)> = BTreeSet::new();
    let mut cursor = clamped_today;
    loop {
        if cursor < start {
            break;
        }
        let kills = daily_dm.get(&cursor).copied().unwrap_or(0);
        if kills >= daily_target {
            streak += 1;
            perfect_days += 1;
        } else if cursor == today {
            // Сегодняшний день ещё не закрыт — не ломаем серию.
        } else {
            let week = iso_week_key(cursor);
            if used_rest_weeks.contains(&week) {
                break;
            }
            used_rest_weeks.insert(week);
            rest_days_used += 1;
        }
        match cursor.checked_sub_signed(Duration::days(1)) {
            Some(previous) => cursor = previous,
            None => break,
        }
    }
    // perfect_days считаем по всему циклу, а не только по стрику.
    let mut perfect_all: u32 = 0;
    let mut cursor = start;
    while cursor <= clamped_today {
        if daily_dm.get(&cursor).copied().unwrap_or(0) >= daily_target {
            perfect_all += 1;
        }
        match cursor.checked_add_signed(Duration::days(1)) {
            Some(next) => cursor = next,
            None => break,
        }
    }

    let avg_daily_kills = ratio(total_kills as f64, elapsed_days.max(1) as f64);
    let remaining = challenge.target_kills.saturating_sub(total_kills);
    let forecast_close = if remaining == 0 {
        Some(clamped_today)
    } else if avg_daily_kills > 0.5 {
        let days_needed = (remaining as f64 / avg_daily_kills).ceil() as i64;
        clamped_today
            .checked_add_signed(Duration::days(days_needed.max(1)))
            .or(Some(end))
    } else {
        None
    };
    ChallengeProgress {
        challenge: challenge.clone(),
        today,
        day_index: challenge.day_index(clamped_today).unwrap_or(challenge.days),
        total_kills,
        target_kills: challenge.target_kills,
        expected_kills,
        delta_kills,
        streak_days: streak,
        perfect_days: perfect_all.max(perfect_days),
        rest_days_used,
        forecast_close,
        avg_daily_kills,
        completed: total_kills >= challenge.target_kills,
        days_left: challenge.days.saturating_sub(elapsed_days),
    }
}

// ---------------------------------------------------------------------------
// Анти-тильт: эвристики для coach
// ---------------------------------------------------------------------------

/// Проверка «пора закрывать поиск» по последним матчам.
pub fn tilt_signals(matches: &[FaceitMatch], daily_limit: u32) -> Vec<String> {
    let mut signals = Vec::new();
    let tail: Vec<&FaceitMatch> = matches.iter().rev().take(2).collect();
    if tail.len() == 2 && tail.iter().all(|m| m.state.is_negative()) {
        signals.push(format!(
            "последние 2 матча со статусом «{}»/«{}»",
            tail[1].state.ru(),
            tail[0].state.ru()
        ));
    }
    if matches.len() as u32 > daily_limit {
        signals.push(format!(
            "сегодня {} матчей при лимите {daily_limit}",
            matches.len()
        ));
    }
    if matches.len() >= 3 {
        let all = MatchAggregate::from_matches(matches);
        let tail_slice = &matches[matches.len() - 2..];
        let tail_agg = MatchAggregate::from_matches(tail_slice);
        if all.adr() > 0.0 && tail_agg.adr() < all.adr() * 0.75 {
            signals.push(format!(
                "ADR последних двух матчей {:.0} против среднего {:.0}",
                tail_agg.adr(),
                all.adr()
            ));
        }
    }
    let negative = matches.iter().filter(|m| m.state.is_negative()).count();
    if negative >= 3 && (negative as f64 / matches.len() as f64) >= 0.6 {
        signals.push(format!(
            "{negative} из {} матчей отмечены как «устал»/«тильт»",
            matches.len()
        ));
    }
    signals
}

/// Сколько матчей подряд в конце со статусом «тильт».
pub fn tilted_streak(matches: &[FaceitMatch]) -> usize {
    let mut count = 0usize;
    for m in matches.iter().rev() {
        if m.state == MatchState::Tilted || m.state == MatchState::Tired {
            count += 1;
        } else {
            break;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// Топ ошибок
// ---------------------------------------------------------------------------

/// Топ категорий ошибок: (категория, всего, исправлено).
pub fn top_mistakes(mistakes: &[Mistake], limit: usize) -> Vec<(MistakeCategory, usize, usize)> {
    let mut counter: BTreeMap<MistakeCategory, (usize, usize)> = BTreeMap::new();
    for mistake in mistakes {
        let entry = counter.entry(mistake.category).or_insert((0, 0));
        entry.0 += 1;
        if mistake.fixed {
            entry.1 += 1;
        }
    }
    let mut rows: Vec<(MistakeCategory, usize, usize)> = counter
        .into_iter()
        .map(|(category, (total, fixed))| (category, total, fixed))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(limit);
    rows
}

/// Сколько привычек исправлено (отмечено `fixed`).
pub fn fixed_habits(mistakes: &[Mistake]) -> usize {
    mistakes.iter().filter(|m| m.fixed).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        parse_timestamp, Challenge, CsActivity, EntryStats, FaceitMatch, GameClock, MatchState,
        Mistake, MistakeCategory, Side, SleepLog, CHALLENGE_TARGET_KILLS,
    };
    use chrono::TimeZone;

    fn dt(raw: &str) -> DateTime<Utc> {
        parse_timestamp(raw).expect("время")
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
            assists: 2,
            headshots: kills / 2,
            damage: kills * 90,
            weapon_kills: [("ak47".to_string(), kills / 2)].into_iter().collect(),
        }
    }

    fn fcm(
        id: &str,
        start: &str,
        minutes: i64,
        kills: u32,
        deaths: u32,
        damage: u32,
        rounds: u32,
        entry: EntryStats,
        state: MatchState,
    ) -> FaceitMatch {
        let started_at = dt(start);
        FaceitMatch {
            match_id: id.to_string(),
            started_at,
            finished_at: started_at + Duration::minutes(minutes),
            map: "Mirage".to_string(),
            side_start: Side::T,
            score: "13:9".to_string(),
            outcome: MatchOutcome::Win,
            kills,
            assists: 4,
            deaths,
            damage,
            rounds,
            headshots: kills / 2,
            multi_2k: 2,
            multi_3k: 1,
            multi_4k: 0,
            multi_5k: 0,
            entry_t: entry,
            entry_ct: EntryStats::default(),
            elo_before: Some(2000),
            elo_after: Some(2010),
            state,
            source: "import".to_string(),
        }
    }

    fn entry(attempts: u32, kills: u32, first_deaths: u32, trades: u32) -> EntryStats {
        EntryStats::new(attempts, kills, first_deaths, trades)
    }

    #[test]
    fn sessions_split_by_idle_timeout() {
        let clock = GameClock::new(300, 4).unwrap();
        let activities = vec![
            activity("2026-01-05T10:00:00Z", 20, CsMode::DmPro, 60),
            activity("2026-01-05T10:25:00Z", 20, CsMode::DmPro, 55),
            // разрыв 40 минут > 30 → новая сессия
            activity("2026-01-05T11:25:00Z", 15, CsMode::DmPro, 40),
            // смена режима → новая сессия даже при малом разрыве
            activity("2026-01-05T11:45:00Z", 10, CsMode::Kz, 0),
        ];
        let sessions = build_cs_sessions(&activities, 30, &clock);
        assert_eq!(sessions.len(), 3);
        assert_eq!(sessions[0].kills, 115);
        assert_eq!(sessions[0].activity_count, 2);
        assert_eq!(sessions[1].kills, 40);
        assert_eq!(sessions[2].mode, CsMode::Kz);
        assert_eq!(
            sessions[0].ended_at,
            dt("2026-01-05T10:45:00Z"),
            "конец первой сессии — конец последней активности в ней"
        );
    }

    #[test]
    fn idle_threshold_is_configurable() {
        let clock = GameClock::new(300, 4).unwrap();
        // разрыв между активностями — 45 минут
        let activities = vec![
            activity("2026-01-05T10:00:00Z", 20, CsMode::Dm, 40),
            activity("2026-01-05T11:05:00Z", 20, CsMode::Dm, 40),
        ];
        assert_eq!(build_cs_sessions(&activities, 30, &clock).len(), 2);
        assert_eq!(build_cs_sessions(&activities, 60, &clock).len(), 1);
    }

    #[test]
    fn sessions_classified_against_faceit() {
        let clock = GameClock::new(300, 4).unwrap();
        let activities = vec![
            activity("2026-01-05T10:00:00Z", 25, CsMode::Dm, 160), // до катки
            activity("2026-01-05T13:10:00Z", 10, CsMode::Dm, 45),  // между катками
            activity("2026-01-05T15:30:00Z", 20, CsMode::Dm, 90),  // после каток
        ];
        let mut sessions = build_cs_sessions(&activities, 30, &clock);
        let matches = vec![
            fcm("1-a", "2026-01-05T12:00:00Z", 45, 20, 15, 2000, 22, entry(5, 3, 2, 1), MatchState::Focused),
            fcm("1-b", "2026-01-05T13:30:00Z", 50, 18, 17, 1800, 24, entry(4, 1, 3, 1), MatchState::Focused),
        ];
        classify_sessions(&mut sessions, &matches);
        assert_eq!(sessions[0].classification, SessionClass::PreMatchWarmup);
        assert_eq!(sessions[1].classification, SessionClass::BetweenMatches);
        assert_eq!(sessions[2].classification, SessionClass::PostMatchCooldown);
        assert_eq!(dm_kills_before_first_match(&sessions, Some(matches[0].started_at)), 160);
    }

    #[test]
    fn sessions_without_matches_are_standalone() {
        let mut sessions = vec![CsSession {
            started_at: dt("2026-01-05T10:00:00Z"),
            ended_at: dt("2026-01-05T10:20:00Z"),
            mode: CsMode::Dm,
            map: String::new(),
            server: String::new(),
            kills: 50,
            deaths: 20,
            assists: 0,
            headshots: 20,
            damage: 4000,
            weapon_kills: BTreeMap::new(),
            activity_count: 1,
            classification: SessionClass::PreMatchWarmup,
            game_day: NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
        }];
        classify_sessions(&mut sessions, &[]);
        assert_eq!(sessions[0].classification, SessionClass::StandaloneGrind);
    }

    #[test]
    fn aggregate_metrics_are_correct() {
        let matches = vec![
            fcm("1-a", "2026-01-05T12:00:00Z", 45, 20, 10, 2000, 20, entry(5, 3, 2, 1), MatchState::Focused),
            fcm("1-b", "2026-01-05T13:00:00Z", 50, 30, 30, 3000, 30, entry(5, 2, 3, 2), MatchState::Focused),
        ];
        let agg = MatchAggregate::from_matches(&matches);
        assert_eq!(agg.matches, 2);
        assert_eq!(agg.kills, 50);
        assert_eq!(agg.deaths, 40);
        assert_eq!(agg.rounds, 50);
        assert!((agg.avg_kills() - 25.0).abs() < 1e-9);
        assert!((agg.kd() - 1.25).abs() < 1e-9);
        assert!((agg.adr() - 100.0).abs() < 1e-9);
        assert!((agg.kpr() - 1.0).abs() < 1e-9);
        assert!((agg.dpr() - 0.8).abs() < 1e-9);
        assert!((agg.hs_pct() - 50.0).abs() < 1e-9);
        assert_eq!(agg.entry_diff(), 0);
        assert!((agg.entry_success_pct() - 50.0).abs() < 1e-9);
        assert!((agg.traded_death_pct() - 60.0).abs() < 1e-9);
        assert!((agg.entry_attempt_pct() - 20.0).abs() < 1e-9);
        assert!((agg.entry_kills_per_round() - 0.1).abs() < 1e-9);
        // в каждом матче 2k×2 + 3k×1 = 3 мультикилла → 6 на 50 раундов = 12%
        assert!((agg.multi_kill_impact() - 12.0).abs() < 1e-9);
        assert!(agg.summary_line().contains("AVG 25.0"));
    }

    #[test]
    fn empty_aggregate_does_not_divide_by_zero() {
        let agg = MatchAggregate::default();
        assert_eq!(agg.avg_kills(), 0.0);
        assert_eq!(agg.adr(), 0.0);
        assert_eq!(agg.entry_success_pct(), 0.0);
        assert_eq!(agg.traded_death_pct(), 0.0);
    }

    #[test]
    fn faceit_day_time_merges_overlaps_and_counts_pauses() {
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let matches = vec![
            fcm("1-a", "2026-01-05T12:00:00Z", 40, 20, 10, 2000, 22, entry(4, 2, 2, 1), MatchState::Focused),
            // пересечение с предыдущим матчем (наложение 5 минут)
            fcm("1-b", "2026-01-05T12:35:00Z", 45, 18, 16, 1900, 24, entry(4, 1, 3, 1), MatchState::Focused),
            fcm("1-c", "2026-01-05T14:00:00Z", 30, 15, 15, 1500, 20, entry(3, 1, 2, 0), MatchState::Focused),
        ];
        let summary = faceit_day_summary(day, &matches);
        assert_eq!(summary.match_count, 3);
        // [12:00–13:20] = 80 мин, [14:00–14:30] = 30 мин → 110 мин
        assert_eq!(summary.net_play_seconds, 110 * 60);
        // окно 12:00–14:30 = 150 мин, паузы = 40 мин
        assert_eq!(summary.session_span_seconds, 150 * 60);
        assert_eq!(summary.pause_seconds, 40 * 60);
        assert_eq!(summary.overlaps_fixed, 1);
    }

    #[test]
    fn day_totals_adds_cybershoke_and_respects_timezone() {
        // UTC+5, граница дня 04:00: ночная катка 2026-01-04 23:30 UTC
        // = 2026-01-05 04:30 по Екатеринбургу → игровой день 5 января.
        let clock = GameClock::new(300, 4).unwrap();
        let late_match = fcm(
            "1-night",
            "2026-01-04T23:30:00Z",
            50,
            22,
            14,
            2200,
            24,
            entry(5, 3, 2, 1),
            MatchState::Focused,
        );
        let day = clock.game_day(late_match.started_at);
        assert_eq!(day, NaiveDate::from_ymd_opt(2026, 1, 5).unwrap());

        // Разминка в 03:00 UTC = 08:00 локально того же игрового дня.
        let warmup_activity = activity("2026-01-05T03:00:00Z", 30, CsMode::Dm, 180);
        let sessions = build_cs_sessions(&[warmup_activity], 30, &clock);
        let matches = vec![late_match.clone()];
        let totals = day_totals(day, &matches, &sessions);
        assert_eq!(totals.dm_kills, 180);
        assert_eq!(totals.cs_minutes, 30);
        assert_eq!(totals.faceit.net_play_seconds, 50 * 60);
        // Сессии не пересекаются с матчем: 30 + 50 = 80 минут.
        assert_eq!(totals.total_seconds, 80 * 60);
        assert!(totals.has_full_warmup);
        assert_eq!(totals.dm_kills_before_first_match, 180);
    }

    #[test]
    fn day_totals_without_overlap_does_not_double_count() {
        let clock = GameClock::new(300, 4).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let matches = vec![fcm(
            "1-a",
            "2026-01-05T12:00:00Z",
            50,
            20,
            15,
            2000,
            22,
            entry(5, 3, 2, 1),
            MatchState::Focused,
        )];
        // Сессия «поверх» матча (например, параллельный DM-сервер) не должна суммироваться дважды.
        let sessions = vec![CsSession {
            started_at: dt("2026-01-05T12:10:00Z"),
            ended_at: dt("2026-01-05T12:30:00Z"),
            mode: CsMode::Dm,
            map: String::new(),
            server: String::new(),
            kills: 40,
            deaths: 20,
            assists: 0,
            headshots: 20,
            damage: 3000,
            weapon_kills: BTreeMap::new(),
            activity_count: 1,
            classification: SessionClass::BetweenMatches,
            game_day: day,
        }];
        let totals = day_totals(day, &matches, &sessions);
        assert_eq!(totals.total_seconds, 50 * 60);
        assert_eq!(totals.cs_minutes, 20);
    }

    #[test]
    fn windows_split_by_game_day() {
        let clock = GameClock::new(300, 4).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 1, 10).unwrap();
        let challenge = Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        let matches = vec![
            fcm("1-a", "2026-01-03T12:00:00Z", 45, 20, 10, 2000, 22, entry(4, 2, 2, 1), MatchState::Focused),
            fcm("1-b", "2026-01-08T12:00:00Z", 45, 20, 10, 2000, 22, entry(4, 2, 2, 1), MatchState::Focused),
            fcm("1-c", "2026-01-10T12:00:00Z", 45, 20, 10, 2000, 22, entry(4, 2, 2, 1), MatchState::Focused),
        ];
        let analysis = build_analysis(
            matches,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            challenge,
            clock,
            30,
            today,
        );
        assert_eq!(analysis.window_matches(7).len(), 2);
        assert_eq!(analysis.previous_window_matches(7).len(), 1);
        assert_eq!(analysis.last_matches(2).len(), 2);
        assert_eq!(analysis.today_view().match_count(), 1);
    }

    #[test]
    fn warmup_comparison_splits_days() {
        let clock = GameClock::new(300, 4).unwrap();
        let day_with = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let day_without = NaiveDate::from_ymd_opt(2026, 1, 6).unwrap();
        let with_matches = vec![fcm("1-a", "2026-01-05T12:00:00Z", 45, 25, 12, 2600, 22, entry(6, 4, 2, 1), MatchState::Focused)];
        let without_matches = vec![fcm("1-b", "2026-01-06T12:00:00Z", 45, 15, 18, 1600, 22, entry(3, 1, 2, 0), MatchState::Focused)];
        let warmup = activity("2026-01-05T10:00:00Z", 40, CsMode::Dm, 180);
        let no_warmup = activity("2026-01-06T10:00:00Z", 10, CsMode::Dm, 40);
        let analysis = build_analysis(
            [with_matches.clone(), without_matches.clone()].concat(),
            vec![warmup, no_warmup],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()),
            clock,
            30,
            day_without,
        );
        let comparison = compare_warmup_days(&[analysis.day(day_with), analysis.day(day_without)]);
        assert_eq!(comparison.full_days, 1);
        assert_eq!(comparison.no_days, 1);
        assert!(comparison.avg_delta > 0.0);
        assert!(comparison.adr_delta > 0.0);
        assert!(comparison.entry_diff_delta > 0.0);
    }

    #[test]
    fn slump_detector_flags_drop_on_30_matches() {
        let mut baseline = Vec::new();
        let mut recent = Vec::new();
        for index in 0..10 {
            baseline.push(fcm(
                &format!("b-{index}"),
                &format!("2026-01-{:02}T12:00:00Z", index + 1),
                45,
                25,
                14,
                2600,
                22,
                entry(5, 3, 2, 1),
                MatchState::Focused,
            ));
        }
        for index in 0..10 {
            recent.push(fcm(
                &format!("r-{index}"),
                &format!("2026-01-{:02}T12:00:00Z", index + 11),
                45,
                14,
                19,
                1500,
                22,
                entry(5, 1, 4, 1),
                MatchState::Tilted,
            ));
        }
        let report = detect_slump(&recent, &baseline, 30);
        assert!(report.is_slump);
        assert!(report.avg_ratio < 0.85);
        assert!(report.adr_ratio < 0.88);
        assert!(report.signals.iter().any(|s| s.contains("AVG")));
    }

    #[test]
    fn slump_detector_needs_data() {
        let one = vec![fcm("1-a", "2026-01-05T12:00:00Z", 45, 20, 15, 2000, 22, entry(5, 3, 2, 1), MatchState::Focused)];
        let report = detect_slump(&one, &one, 30);
        assert!(!report.is_slump);
        assert!(report.signals[0].contains("мало данных"));
    }

    #[test]
    fn playtime_buckets_and_sleep_correlation() {
        let mut perf = Vec::new();
        for index in 0..9 {
            perf.push(DayPerformance {
                day: NaiveDate::from_ymd_opt(2026, 1, index as u32 + 1).unwrap(),
                match_count: 1 + index as usize,
                net_seconds: (1 + index as i64) * 3600,
                sleep_minutes: Some(360 + index as i64 * 30),
                adr_avg: 60.0 + index as f64 * 4.0,
                last_match_adr: Some(55.0 + index as f64 * 4.0),
                adr_drop: 5.0,
                avg_kills: 18.0 + index as f64,
                entry_diff: index as i64 - 4,
            });
        }
        let report = playtime_impact(&perf);
        assert_eq!(report.short.days, 3);
        assert_eq!(report.medium.days, 2);
        assert_eq!(report.long.days, 4);
        let corr = report.sleep_adr_correlation.expect("корреляция есть");
        assert!(corr > 0.9, "сон и ADR растут вместе: {corr}");
        assert!(report.sleep_avg_minutes > 0.0);
    }

    #[test]
    fn pearson_handles_degenerate_input() {
        assert_eq!(pearson(&[1.0, 2.0], &[1.0, 2.0]), None);
        assert_eq!(pearson(&[1.0, 1.0, 1.0], &[1.0, 2.0, 3.0]), None);
        let corr = pearson(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]).unwrap();
        assert!((corr - 1.0).abs() < 1e-9);
    }

    fn day_map(entries: &[(u32, u32)]) -> BTreeMap<NaiveDate, u32> {
        let mut map = BTreeMap::new();
        for (day, kills) in entries {
            map.insert(NaiveDate::from_ymd_opt(2026, 1, *day).unwrap(), *kills);
        }
        map
    }

    #[test]
    fn challenge_progress_tracks_deficit_and_forecast() {
        let challenge = Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        let daily = day_map(&[(1, 250), (2, 250), (3, 120)]);
        let today = NaiveDate::from_ymd_opt(2026, 1, 3).unwrap();
        let progress = challenge_progress(&challenge, &daily, today);
        assert_eq!(progress.day_index, 3);
        assert_eq!(progress.total_kills, 620);
        assert_eq!(progress.expected_kills, 750);
        assert_eq!(progress.delta_kills, -130);
        assert_eq!(progress.streak_days, 2, "третий день ещё не закрыт");
        assert_eq!(progress.perfect_days, 2);
        assert!(progress.forecast_close.is_some());
        assert!(!progress.completed);
        assert_eq!(progress.days_left, 27);
    }

    #[test]
    fn one_rest_day_per_week_keeps_streak() {
        let challenge = Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        // 1 и 2 января — цель, 3 января — отдых, 4 января — цель.
        let daily = day_map(&[(1, 260), (2, 255), (4, 270)]);
        let today = NaiveDate::from_ymd_opt(2026, 1, 4).unwrap();
        let progress = challenge_progress(&challenge, &daily, today);
        assert_eq!(progress.streak_days, 3, "один день отдыха не ломает серию");
        assert_eq!(progress.rest_days_used, 1);
        assert_eq!(progress.total_kills, 785);
    }

    #[test]
    fn second_rest_day_in_same_week_breaks_streak() {
        let challenge = Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        let daily = day_map(&[(1, 260), (2, 30), (4, 270)]);
        let today = NaiveDate::from_ymd_opt(2026, 1, 4).unwrap();
        let progress = challenge_progress(&challenge, &daily, today);
        assert_eq!(progress.streak_days, 1);
        assert_eq!(progress.rest_days_used, 1);
    }

    #[test]
    fn completed_challenge_forecasts_today() {
        let challenge = Challenge {
            started_on: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            days: 30,
            target_kills: CHALLENGE_TARGET_KILLS,
        };
        let daily = day_map(&[(1, 4000), (2, 3600)]);
        let today = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        let progress = challenge_progress(&challenge, &daily, today);
        assert!(progress.completed);
        assert_eq!(progress.forecast_close, Some(today));
        assert!(progress.delta_kills > 0);
    }

    #[test]
    fn tilt_signals_detect_negative_streak_and_limit() {
        let matches = vec![
            fcm("1-a", "2026-01-05T12:00:00Z", 45, 25, 12, 2600, 22, entry(5, 3, 2, 1), MatchState::Tilted),
            fcm("1-b", "2026-01-05T13:00:00Z", 45, 20, 16, 2000, 22, entry(5, 2, 3, 1), MatchState::Tired),
        ];
        let signals = tilt_signals(&matches, 5);
        assert!(signals.iter().any(|s| s.contains("последние 2 матча")));
        assert_eq!(tilted_streak(&matches), 2);
        let empty: Vec<FaceitMatch> = Vec::new();
        assert!(tilt_signals(&empty, 5).is_empty());
    }

    #[test]
    fn tilt_signals_detect_over_limit() {
        let mut matches = Vec::new();
        for index in 0..6 {
            matches.push(fcm(
                &format!("1-{index}"),
                "2026-01-05T12:00:00Z",
                45,
                20,
                15,
                2000,
                22,
                entry(5, 3, 2, 1),
                MatchState::Focused,
            ));
        }
        let signals = tilt_signals(&matches, 5);
        assert!(signals.iter().any(|s| s.contains("лимите 5")));
    }

    #[test]
    fn mistakes_top_and_fixed_counter() {
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 1, 5, 20, 0, 0).unwrap();
        let make = |category: MistakeCategory, fixed: bool| Mistake {
            id: 0,
            game_day: day,
            created_at: now,
            category,
            map: "Mirage".to_string(),
            round_no: None,
            tick: None,
            match_ref: String::new(),
            note: String::new(),
            fixed,
        };
        let mistakes = vec![
            make(MistakeCategory::DryPeek, false),
            make(MistakeCategory::DryPeek, true),
            make(MistakeCategory::SprayHigh, false),
        ];
        let top = top_mistakes(&mistakes, 2);
        assert_eq!(top[0].0, MistakeCategory::DryPeek);
        assert_eq!(top[0].1, 2);
        assert_eq!(top[0].2, 1);
        assert_eq!(fixed_habits(&mistakes), 1);
    }

    #[test]
    fn sleep_log_used_for_daily_performance() {
        let clock = GameClock::new(300, 4).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let sleep = vec![SleepLog {
            id: 1,
            game_day: day,
            bed_at: dt("2026-01-04T22:00:00Z"),
            wake_at: dt("2026-01-05T06:00:00Z"),
            duration_minutes: 480,
            wellbeing: 4,
            note: String::new(),
        }];
        let analysis = build_analysis(
            vec![
                fcm("1-a", "2026-01-05T12:00:00Z", 45, 25, 12, 2600, 22, entry(5, 3, 2, 1), MatchState::Focused),
                fcm("1-b", "2026-01-05T13:00:00Z", 45, 12, 18, 1200, 22, entry(4, 1, 3, 1), MatchState::Focused),
            ],
            Vec::new(),
            sleep,
            Vec::new(),
            Vec::new(),
            Challenge::default_from(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()),
            clock,
            30,
            day,
        );
        assert_eq!(analysis.sleep_minutes(day), Some(480));
        let perf = daily_performance(&[analysis.day(day)], &analysis.sleep);
        assert_eq!(perf.len(), 1);
        assert_eq!(perf[0].sleep_minutes, Some(480));
        assert!(perf[0].adr_drop > 0.0, "второй матч был слабее среднего");
    }
}
