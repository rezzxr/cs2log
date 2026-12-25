//! Интерактивный TUI на `ratatui` + `crossterm`.
//!
//! Клавиши: `1`–`6` — вкладки, `Tab`/`Shift+Tab` — следующая/предыдущая,
//! `↑`/`↓` и `j`/`k` — перемещение по спискам, `q`/`Esc` — выход,
//! `r` — перечитать данные, `e` — экспорт Markdown-отчёта дня,
//! `b` — резервная копия БД, `f` — фильтр матчей FACEIT.
//! Никаких numpad-комбинаций и Print Screen не требуется.

use std::io;
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Gauge, List, ListItem, Paragraph, Row, Table, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::coach::{break_reminder, CoachPlan};
use crate::db::{Db, DbStats};
use crate::error::{AppError, AppResult};
use crate::metrics::{
    session_hs_pct, session_kpm, top_mistakes, weapon_totals, Analysis, MatchAggregate,
};
use crate::models::{
    fmt_day, fmt_hms, CsSession, FaceitMatch, MatchOutcome, MistakeCategory, Profile, SensEntry,
    SessionClass,
};
use crate::reports::{export_report, ReportFormat, ReportScope};

/// Вкладки интерфейса.
const TABS: [&str; 6] = [
    "1 Обзор",
    "2 CYBERSHOKE",
    "3 FACEIT",
    "4 Карты/энтри",
    "5 Ошибки/демо",
    "6 Профили/отчёты",
];

/// Фильтр матчей на вкладке FACEIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchFilter {
    All,
    Wins,
    Losses,
    Tilted,
}

impl MatchFilter {
    pub fn next(&self) -> Self {
        match self {
            MatchFilter::All => MatchFilter::Wins,
            MatchFilter::Wins => MatchFilter::Losses,
            MatchFilter::Losses => MatchFilter::Tilted,
            MatchFilter::Tilted => MatchFilter::All,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            MatchFilter::All => "все матчи",
            MatchFilter::Wins => "только победы",
            MatchFilter::Losses => "только поражения",
            MatchFilter::Tilted => "тильт/усталость",
        }
    }

    pub fn allows(&self, m: &FaceitMatch) -> bool {
        match self {
            MatchFilter::All => true,
            MatchFilter::Wins => m.outcome == MatchOutcome::Win,
            MatchFilter::Losses => m.outcome == MatchOutcome::Loss,
            MatchFilter::Tilted => m.state.is_negative(),
        }
    }
}

/// Все данные, которые показывает интерфейс.
pub struct TuiData {
    pub analysis: Analysis,
    pub plan: CoachPlan,
    pub profiles: Vec<Profile>,
    pub stats: DbStats,
    pub sens_history: Vec<SensEntry>,
    pub demos: Vec<(i64, String, String, usize, DateTime<Utc>)>,
    pub backups: Vec<(DateTime<Utc>, String, String)>,
    pub last_export: Option<String>,
}

impl TuiData {
    fn load(db: &Db) -> AppResult<Self> {
        let context = crate::reports::load_context(db)?;
        let plan = crate::reports::plan_for_context(&context);
        let stats = db.stats()?;
        let demos = db.demo_files()?;
        let backups = db.backups()?;
        Ok(TuiData {
            analysis: context.analysis,
            plan,
            profiles: context.profiles,
            stats,
            sens_history: context.sens_history,
            demos,
            backups,
            last_export: None,
        })
    }
}

/// Состояние приложения.
pub struct TuiApp {
    db: Db,
    cfg: crate::models::Config,
    data: TuiData,
    tab: usize,
    selected: [usize; 6],
    filter: MatchFilter,
    status: String,
    status_is_error: bool,
    started: Instant,
    reminder_shown: bool,
    should_quit: bool,
}

impl TuiApp {
    pub fn new(db: Db) -> AppResult<Self> {
        let cfg = db.load_config()?;
        let data = TuiData::load(&db)?;
        Ok(TuiApp {
            db,
            cfg,
            data,
            tab: 0,
            selected: [0; 6],
            filter: MatchFilter::All,
            status: "готово · 1–6 вкладки · q выход · r обновить".to_string(),
            status_is_error: false,
            started: Instant::now(),
            reminder_shown: false,
            should_quit: false,
        })
    }

    fn reload(&mut self) {
        match TuiData::load(&self.db) {
            Ok(data) => {
                self.data = data;
                self.status = "данные перечитаны".to_string();
                self.status_is_error = false;
            }
            Err(err) => self.set_error(err),
        }
    }

    fn set_error(&mut self, err: AppError) {
        self.status = err.user_message().replace('\n', " ");
        self.status_is_error = true;
    }

    fn set_status(&mut self, text: impl Into<String>) {
        self.status = text.into();
        self.status_is_error = false;
    }

    fn elapsed_minutes(&self) -> u32 {
        (self.started.elapsed().as_secs() / 60).min(u32::MAX as u64) as u32
    }

    fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('1') => self.tab = 0,
            KeyCode::Char('2') => self.tab = 1,
            KeyCode::Char('3') => self.tab = 2,
            KeyCode::Char('4') => self.tab = 3,
            KeyCode::Char('5') => self.tab = 4,
            KeyCode::Char('6') => self.tab = 5,
            KeyCode::Tab => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::BackTab => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Right => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::Left => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('f') => {
                self.filter = self.filter.next();
                self.selected[2] = 0;
                self.set_status(format!("фильтр FACEIT: {}", self.filter.label()));
            }
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('e') => self.export_day(),
            KeyCode::Char('b') => self.backup(),
            KeyCode::Char('p') => self.push_parse_message(modifiers),
            _ => {}
        }
    }

    /// `p` — подсказка по профилям (без буфера обмена и внешних буферов).
    fn push_parse_message(&mut self, modifiers: KeyModifiers) {
        let text = if modifiers.contains(KeyModifiers::SHIFT) {
            "профили: profile add cybershoke <ник|URL|SteamID64>, profile add faceit <ник|URL>"
        } else {
            "подсказка: `profile add`, `sync cybershoke`, `sync faceit`, `import cybershoke|faceit <файл>`"
        };
        self.set_status(text);
    }

    fn move_selection(&mut self, delta: i32) {
        let length = self.current_list_len();
        if length == 0 {
            self.selected[self.tab] = 0;
            return;
        }
        let current = self.selected[self.tab] as i32 + delta;
        self.selected[self.tab] = current.clamp(0, length as i32 - 1) as usize;
    }

    fn current_list_len(&self) -> usize {
        match self.tab {
            1 => self.recent_sessions(7).len(),
            2 => self.filtered_matches().len(),
            3 => self.map_rows().len(),
            4 => self.data.demos.len(),
            5 => self.data.profiles.len(),
            _ => 0,
        }
    }

    fn export_day(&mut self) {
        let dir = crate::reports::default_export_dir();
        match export_report(
            &self.data.analysis,
            &self.data.plan,
            ReportScope::Day,
            ReportFormat::Markdown,
            &dir,
        ) {
            Ok(path) => {
                let text = path.to_string_lossy().to_string();
                self.data.last_export = Some(text.clone());
                self.set_status(format!("отчёт сохранён: {text}"));
            }
            Err(err) => self.set_error(err),
        }
    }

    fn backup(&mut self) {
        match self.db.backup("tui-manual") {
            Ok(path) => {
                let text = path.to_string_lossy().to_string();
                self.set_status(format!("резервная копия: {text}"));
                self.reload();
            }
            Err(err) => self.set_error(err),
        }
    }

    fn recent_sessions(&self, days: i64) -> Vec<CsSession> {
        self.data.analysis.window_sessions(days)
    }

    fn filtered_matches(&self) -> Vec<FaceitMatch> {
        let mut matches = self.data.analysis.last_matches(30);
        matches.retain(|m| self.filter.allows(m));
        matches.reverse();
        matches
    }

    fn map_rows(&self) -> Vec<(String, MatchAggregate)> {
        crate::metrics::map_aggregates(&self.data.analysis.last_matches(30))
    }

    fn today_matches(&self) -> Vec<FaceitMatch> {
        self.data.analysis.today_view().matches
    }
}

/// Запустить TUI (блокирующий цикл до `q`).
pub fn run(db: Db) -> AppResult<()> {
    let mut app = TuiApp::new(db)?;
    enable_raw_mode().map_err(|err| AppError::io("включение raw-режима", err))?;
    let mut stdout = io::stdout();
    crossterm::execute!(stdout, EnterAlternateScreen)
        .map_err(|err| AppError::io("переход в альтернативный экран", err))?;
    let guard = ScreenGuard;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|err| AppError::io("инициализация терминала", err))?;
    let result = event_loop(&mut terminal, &mut app);
    drop(guard);
    result
}

struct ScreenGuard;

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = crossterm::execute!(io::stdout(), LeaveAlternateScreen);
    }
}

fn event_loop<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    app: &mut TuiApp,
) -> AppResult<()> {
    loop {
        terminal
            .draw(|frame| draw(frame, app))
            .map_err(|err| AppError::io("отрисовка кадра", err))?;
        if app.should_quit {
            return Ok(());
        }
        // Мягкое напоминание о паузе: срабатывает один раз за сессию окна.
        let threshold = app.cfg.session_reminder_minutes;
        if !app.reminder_shown {
            if let Some(text) = break_reminder(app.elapsed_minutes(), threshold) {
                app.set_status(text);
                app.reminder_shown = true;
            }
        }
        if event::poll(Duration::from_millis(500))
            .map_err(|err| AppError::io("опрос событий терминала", err))?
        {
            match event::read().map_err(|err| AppError::io("чтение события терминала", err))? {
                Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                    app.handle_key(key.code, key.modifiers)
                }
                Event::Resize(_, _) => {}
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Отрисовка
// ---------------------------------------------------------------------------

fn draw(frame: &mut Frame, app: &TuiApp) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(area);
    draw_header(frame, chunks[0], app);
    match app.tab {
        0 => draw_overview(frame, chunks[1], app),
        1 => draw_cybershoke(frame, chunks[1], app),
        2 => draw_faceit(frame, chunks[1], app),
        3 => draw_maps(frame, chunks[1], app),
        4 => draw_mistakes(frame, chunks[1], app),
        _ => draw_profiles(frame, chunks[1], app),
    }
    draw_footer(frame, chunks[2], app);
}

fn draw_header(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let titles: Vec<Line<'static>> = TABS
        .iter()
        .map(|title| Line::from((*title).to_string()))
        .collect();
    let tabs = Tabs::new(titles)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " CS_GRIND_OS · {} · {} ",
                    fmt_day(app.data.analysis.today),
                    app.data.analysis.clock.offset_label()
                )),
        )
        .select(app.tab)
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::LightGreen)
                .add_modifier(Modifier::BOLD),
        )
        .divider("│");
    frame.render_widget(tabs, area);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let hints = "1–6 вкладки · Tab/←→ переключение · ↑↓/jk список · f фильтр · e экспорт · b бэкап · r обновить · q выход";
    let status_style = if app.status_is_error {
        Style::default().fg(Color::LightRed)
    } else {
        Style::default().fg(Color::Gray)
    };
    let text = vec![
        Line::from(Span::styled(hints, Style::default().fg(Color::DarkGray))),
        Line::from(Span::styled(format!(" {} ", app.status), status_style)),
    ];
    frame.render_widget(
        Paragraph::new(text)
            .block(Block::default().borders(Borders::TOP))
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn block(title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "))
}

fn bar(value: f64, max: f64, width: usize) -> String {
    if max <= 0.0 || width == 0 {
        return " ".repeat(width);
    }
    let ratio = (value / max).clamp(0.0, 1.0);
    let filled = (ratio * width as f64).round() as usize;
    format!("{}{}", "█".repeat(filled.min(width)), "░".repeat(width - filled.min(width)))
}

fn sparkline(values: &[u32]) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if values.is_empty() {
        return "—".to_string();
    }
    let max = *values.iter().max().unwrap_or(&1) as f64;
    values
        .iter()
        .map(|value| {
            if max <= 0.0 {
                LEVELS[0]
            } else {
                let index = ((*value as f64 / max) * (LEVELS.len() - 1) as f64).round() as usize;
                LEVELS[index.min(LEVELS.len() - 1)]
            }
        })
        .collect()
}

fn draw_overview(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let view = app.data.analysis.today_view();
    let plan = &app.data.plan;
    let progress = &app.data.analysis.progress;
    let daily_target = app.data.analysis.challenge.daily_target().max(1);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(4), Constraint::Min(4)])
        .split(area);

    let gauge = Gauge::default()
        .block(block(&format!(
            "DM сегодня: {} / {} · всего {} / {} · стрик {} дн.",
            view.totals.dm_kills,
            daily_target,
            progress.total_kills,
            progress.target_kills,
            progress.streak_days
        )))
        .gauge_style(Style::default().fg(Color::LightGreen).bg(Color::Black))
        .percent(((view.totals.dm_kills as f64 / daily_target as f64) * 100.0).clamp(0.0, 100.0) as u16)
        .label(format!(
            "{:+.0} к графику · прогноз закрытия: {}",
            progress.delta_kills as f64,
            progress
                .forecast_close
                .map(fmt_day)
                .unwrap_or_else(|| "—".to_string())
        ));
    frame.render_widget(gauge, chunks[0]);

    let day_agg = MatchAggregate::from_matches(&view.matches);
    let last7 = MatchAggregate::from_matches(&app.data.analysis.window_matches(7));
    let limit = plan.daily_match_limit;
    let over_limit = view.matches.len() > limit as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(Span::styled(
        "Сегодня",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(format!(
        "FACEIT: {} катк(и) из лимита {}–{} {} · чистое {} · паузы {} мин",
        view.matches.len(),
        3.min(limit),
        limit,
        if over_limit { "⚠ превышение" } else { "ok" },
        fmt_hms(view.totals.faceit.net_play_seconds),
        view.totals.faceit.pause_seconds / 60
    )));
    lines.push(Line::from(format!(
        "Всего за день: {} · CYBERSHOKE {} мин · DM до первой катки: {} киллов ({})",
        fmt_hms(view.totals.total_seconds),
        view.totals.cs_minutes,
        view.totals.dm_kills_before_first_match,
        if view.totals.has_full_warmup { "полная разминка" } else { "неполная" }
    )));
    lines.push(Line::from(format!(
        "День: AVG {:.1} · K/D {:.2} · ADR {:.0} · Entry Diff {:+} · Entry Success {:.0}%",
        day_agg.avg_kills(),
        day_agg.kd(),
        day_agg.adr(),
        day_agg.entry_diff(),
        day_agg.entry_success_pct()
    )));
    lines.push(Line::from(format!(
        "7 дней: AVG {:.1} · ADR {:.0} · HS% {:.0} · Entry Diff {:+} · матчей {}",
        last7.avg_kills(),
        last7.adr(),
        last7.hs_pct(),
        last7.entry_diff(),
        last7.matches
    )));
    let dm_history: Vec<u32> = (0..14)
        .rev()
        .map(|offset| {
            app.data
                .analysis
                .today
                .checked_sub_signed(ChronoDuration::days(offset))
                .and_then(|day| app.data.analysis.daily_dm.get(&day).copied())
                .unwrap_or(0)
        })
        .collect();
    lines.push(Line::from(format!(
        "DM за 14 дней: {}  (макс {} киллов/день)",
        sparkline(&dm_history),
        dm_history.iter().max().copied().unwrap_or(0)
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "План на сессию",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(format!(
        "Задача: {} — {} · разминка {} киллов ≤ {} мин",
        plan.main_task.as_str(),
        plan.main_task.ru(),
        plan.warmup_kills,
        plan.warmup_max_minutes
    )));
    lines.push(Line::from(format!("Упражнение: {}", plan.drill)));
    lines.push(Line::from(format!("Фокус недели: {}", plan.weekly_focus)));
    if plan.anti_tilt.active {
        lines.push(Line::from(Span::styled(
            format!("АНТИ-ТИЛЬТ: {}", plan.anti_tilt.reasons.join("; ")),
            Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD),
        )));
        for action in &plan.anti_tilt.actions {
            lines.push(Line::from(format!("  · {action}")));
        }
    }
    if !plan.sens.ok {
        lines.push(Line::from(Span::styled(
            plan.sens.message.clone(),
            Style::default().fg(Color::Yellow),
        )));
    }
    let text = Paragraph::new(lines)
        .block(block("Сводка дня · лимит каток · фокус"))
        .wrap(Wrap { trim: true });
    frame.render_widget(text, chunks[1]);
}

fn draw_cybershoke(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(area);
    let sessions = app.recent_sessions(7);
    let selected = app.selected[1].min(sessions.len().saturating_sub(1));
    let items: Vec<ListItem> = if sessions.is_empty() {
        vec![ListItem::new("нет сессий — `import cybershoke <файл>` или `sync cybershoke`")]
    } else {
        sessions
            .iter()
            .enumerate()
            .map(|(index, session)| {
                let text = format!(
                    "{}–{} {} · {:<9} {:<10} {:>3} мин · {:>3}K/{:<3}D · KPM {:.2} · HS {:.0}% · {}",
                    app.data.analysis.clock.local_hm(session.started_at),
                    app.data.analysis.clock.local_hm(session.ended_at),
                    fmt_day(session.game_day),
                    session.mode.as_str(),
                    truncate(&session.map, 10),
                    session.duration_minutes(),
                    session.kills,
                    session.deaths,
                    session_kpm(session),
                    session_hs_pct(session),
                    session.classification.as_str()
                );
                let style = if index == selected {
                    Style::default().fg(Color::Black).bg(Color::LightCyan)
                } else if session.classification == SessionClass::PreMatchWarmup {
                    Style::default().fg(Color::LightGreen)
                } else if session.classification == SessionClass::PostMatchCooldown {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(Span::styled(text, style)))
            })
            .collect()
    };
    frame.render_widget(
        List::new(items).block(block("Сессии CYBERSHOKE за 7 дней (↑↓/jk)")),
        chunks[0],
    );

    let weapons = weapon_totals(&sessions);
    let mut right: Vec<Line<'static>> = Vec::new();
    right.push(Line::from(Span::styled(
        "Оружие за 7 дней",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if weapons.is_empty() {
        right.push(Line::from("нет данных по оружию в снимках"));
    } else {
        let max = weapons.values().copied().max().unwrap_or(1) as f64;
        for (weapon, kills) in weapons.iter().take(10) {
            right.push(Line::from(format!(
                "{:<8} {:>4}  {}",
                weapon,
                kills,
                bar(*kills as f64, max, 12)
            )));
        }
    }
    right.push(Line::from(""));
    right.push(Line::from(Span::styled(
        "Разминка и добивка",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    let mut pre = 0u32;
    let mut between = 0u32;
    let mut post = 0u32;
    let mut standalone = 0u32;
    for session in &sessions {
        match session.classification {
            SessionClass::PreMatchWarmup => pre = pre.saturating_add(session.kills),
            SessionClass::BetweenMatches => between = between.saturating_add(session.kills),
            SessionClass::PostMatchCooldown => post = post.saturating_add(session.kills),
            SessionClass::StandaloneGrind => standalone = standalone.saturating_add(session.kills),
        }
    }
    right.push(Line::from(format!("до каток: {pre} киллов")));
    right.push(Line::from(format!("между катками: {between}")));
    right.push(Line::from(format!("после каток: {post}")));
    right.push(Line::from(format!("отдельный гринд: {standalone}")));
    right.push(Line::from(""));
    right.push(Line::from(Span::styled(
        "Киллы по режимам (7 дней)",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    let modes = crate::metrics::kills_by_mode(&sessions);
    if modes.is_empty() {
        right.push(Line::from("нет данных"));
    } else {
        let max = modes.values().copied().max().unwrap_or(1) as f64;
        for (mode, kills) in modes.iter().take(6) {
            right.push(Line::from(format!(
                "{:<10} {:>4} {}",
                mode.as_str(),
                kills,
                bar(*kills as f64, max, 10)
            )));
        }
    }
    right.push(Line::from(""));
    right.push(Line::from(format!(
        "Порог простоя: {} мин (config set idle_threshold_minutes <мин>)",
        app.cfg.idle_threshold_minutes
    )));
    let text = Paragraph::new(right)
        .block(block("Оружие и классификация"))
        .wrap(Wrap { trim: true });
    frame.render_widget(text, chunks[1]);
}

fn draw_faceit(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(5), Constraint::Min(4)])
        .split(area);
    let view = app.data.analysis.today_view();
    let summary = vec![
        Line::from(format!(
            "Сегодня: {} матчей · лимит {} · чистое время {} · паузы {} мин · окно {}",
            view.matches.len(),
            app.data.plan.daily_match_limit,
            fmt_hms(view.totals.faceit.net_play_seconds),
            view.totals.faceit.pause_seconds / 60,
            fmt_hms(view.totals.faceit.session_span_seconds)
        )),
        Line::from(format!(
            "Всего с CYBERSHOKE: {} · DM {} мин · FACEIT {}",
            fmt_hms(view.totals.total_seconds),
            view.totals.cs_minutes,
            fmt_hms(view.totals.faceit.net_play_seconds)
        )),
        Line::from(format!(
            "Фильтр: {} (f) · последние 30 матчей · {}",
            app.filter.label(),
            app.data
                .analysis
                .progress
                .forecast_close
                .map(|day| format!("прогноз закрытия DM: {}", fmt_day(day)))
                .unwrap_or_else(|| "прогноз закрытия DM: нет данных".to_string())
        )),
    ];
    frame.render_widget(
        Paragraph::new(summary).block(block("Дневной наигрыш FACEIT")),
        chunks[0],
    );

    let matches = app.filtered_matches();
    let header = Row::new(vec![
        Cell::from("Время"),
        Cell::from("Карта"),
        Cell::from("Счёт"),
        Cell::from("Исход"),
        Cell::from("K/D/A"),
        Cell::from("ADR"),
        Cell::from("HS"),
        Cell::from("Entry"),
        Cell::from("Эло"),
        Cell::from("Статус"),
    ])
    .style(Style::default().add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = matches
        .iter()
        .enumerate()
        .map(|(index, m)| {
            let aggregate = MatchAggregate::from_matches(std::slice::from_ref(m));
            let style = if index == app.selected[2].min(matches.len().saturating_sub(1)) {
                Style::default().fg(Color::Black).bg(Color::LightCyan)
            } else if m.outcome == MatchOutcome::Win {
                Style::default().fg(Color::LightGreen)
            } else if m.outcome == MatchOutcome::Loss {
                Style::default().fg(Color::LightRed)
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(app.data.analysis.clock.local_hm(m.started_at)),
                Cell::from(truncate(&m.map, 11)),
                Cell::from(m.score.clone()),
                Cell::from(m.outcome.ru()),
                Cell::from(format!("{}/{}/{}", m.kills, m.deaths, m.assists)),
                Cell::from(format!("{:.0}", aggregate.adr())),
                Cell::from(m.headshots.to_string()),
                Cell::from(format!("{:+}", m.entry_t.diff() + m.entry_ct.diff())),
                Cell::from(
                    m.elo_after
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "—".to_string()),
                ),
                Cell::from(m.state.as_str().to_string()),
            ])
            .style(style)
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(6),
            Constraint::Length(12),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(11),
            Constraint::Length(5),
            Constraint::Length(4),
            Constraint::Length(6),
            Constraint::Length(5),
            Constraint::Length(11),
        ],
    )
    .header(header)
    .block(block("Матчи FACEIT (↑↓/jk, f — фильтр)"))
    .column_spacing(1);
    frame.render_widget(table, chunks[1]);
}

fn draw_maps(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let matches = app.data.analysis.last_matches(30);
    let aggregate = MatchAggregate::from_matches(&matches);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(8), Constraint::Min(4)])
        .split(area);
    let entry_t = aggregate.entry_for(true);
    let entry_ct = aggregate.entry_for(false);
    let success = |kills: u32, deaths: u32| -> f64 {
        if kills + deaths == 0 {
            0.0
        } else {
            kills as f64 / (kills + deaths) as f64 * 100.0
        }
    };
    let summary = vec![
        Line::from(format!(
            "Entry Diff {:+} · Entry Success {:.0}% · Attempt {:.0}% · EK/R {:.2}",
            aggregate.entry_diff(),
            aggregate.entry_success_pct(),
            aggregate.entry_attempt_pct(),
            aggregate.entry_kills_per_round()
        )),
        Line::from(format!(
            "T: попыток {} · энтри-убийств {} · первых смертей {} · разменов {} · Success {:.0}%",
            entry_t.attempts,
            entry_t.kills,
            entry_t.first_deaths,
            entry_t.trades,
            success(entry_t.kills, entry_t.first_deaths)
        )),
        Line::from(format!(
            "CT: попыток {} · энтри-убийств {} · первых смертей {} · разменов {} · Success {:.0}%",
            entry_ct.attempts,
            entry_ct.kills,
            entry_ct.first_deaths,
            entry_ct.trades,
            success(entry_ct.kills, entry_ct.first_deaths)
        )),
        Line::from(format!(
            "Traded Death {:.0}% · Multi-kill Impact {:.0}% · Winrate {:.0}% · HS% {:.0}",
            aggregate.traded_death_pct(),
            aggregate.multi_kill_impact(),
            aggregate.win_rate_pct(),
            aggregate.hs_pct()
        )),
        Line::from(Span::styled(
            "Энтри-статистика заполняется из офлайн-выгрузки FACEIT и `match add` (публичное API её не отдаёт)",
            Style::default().fg(Color::DarkGray),
        )),
    ];
    frame.render_widget(
        Paragraph::new(summary).block(block("Энтри T vs CT (30 матчей)")),
        chunks[0],
    );

    let rows_data = app.map_rows();
    let header = Row::new(vec![
        Cell::from("Карта"),
        Cell::from("Матчи"),
        Cell::from("AVG"),
        Cell::from("K/D"),
        Cell::from("ADR"),
        Cell::from("HS%"),
        Cell::from("Entry Diff"),
        Cell::from("Multi%"),
    ])
    .style(Style::default().add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = rows_data
        .iter()
        .enumerate()
        .map(|(index, (map, agg))| {
            let style = if index == app.selected[3].min(rows_data.len().saturating_sub(1)) {
                Style::default().fg(Color::Black).bg(Color::LightCyan)
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(map.clone()),
                Cell::from(agg.matches.to_string()),
                Cell::from(format!("{:.1}", agg.avg_kills())),
                Cell::from(format!("{:.2}", agg.kd())),
                Cell::from(format!("{:.0}", agg.adr())),
                Cell::from(format!("{:.0}", agg.hs_pct())),
                Cell::from(format!("{:+}", agg.entry_diff())),
                Cell::from(format!("{:.0}", agg.multi_kill_impact())),
            ])
            .style(style)
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(13),
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Length(5),
            Constraint::Length(10),
            Constraint::Length(7),
        ],
    )
    .header(header)
    .block(block("Карты (30 матчей)"))
    .column_spacing(1);
    frame.render_widget(table, chunks[1]);
}

fn draw_mistakes(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);
    let mistakes = app.data.analysis.mistakes_window(7);
    let top = top_mistakes(&mistakes, 6);
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(Span::styled(
        "Топ ошибок за 7 дней",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if top.is_empty() {
        lines.push(Line::from("нет записей — `mistake add <категория>`"));
        for category in MistakeCategory::ALL.iter() {
            lines.push(Line::from(format!("  · {}", category.as_str())));
        }
    } else {
        let max = top.first().map(|(_, total, _)| *total as f64).unwrap_or(1.0);
        for (category, total, fixed) in &top {
            lines.push(Line::from(format!(
                "{:<20} {:>3} (испр. {}) {}",
                category.as_str(),
                total,
                fixed,
                bar(*total as f64, max, 8)
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Анти-тильт / фокус",
            Style::default().add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(app.data.plan.weekly_focus.clone()));
        if app.data.plan.anti_tilt.active {
            lines.push(Line::from(Span::styled(
                app.data.plan.anti_tilt.reasons.join("; "),
                Style::default().fg(Color::LightRed),
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(block("Ошибки"))
            .wrap(Wrap { trim: true }),
        chunks[0],
    );

    let mut right: Vec<Line<'static>> = Vec::new();
    right.push(Line::from(Span::styled(
        "Демо и тики demo_gototick",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if app.data.demos.is_empty() {
        right.push(Line::from(
            "нет импортированных демо: `demo import <файл.json> --player <ник>`",
        ));
    } else {
        for (index, (id, match_ref, map, count, imported_at)) in app.data.demos.iter().take(6).enumerate() {
            let style = if index == app.selected[4].min(app.data.demos.len().saturating_sub(1)) {
                Style::default().fg(Color::Black).bg(Color::LightCyan)
            } else {
                Style::default()
            };
            right.push(Line::from(Span::styled(
                format!(
                    "#{id} · {} · {} · событий {} · {}",
                    if match_ref.is_empty() { "—" } else { match_ref },
                    if map.is_empty() { "—" } else { map },
                    count,
                    app.data.analysis.clock.local_dt(*imported_at)
                ),
                style,
            )));
        }
        if let Some((demo_id, _, _, _, _)) =
            app.data.demos.get(app.selected[4].min(app.data.demos.len() - 1))
        {
            match crate::demo_import::report_from_db(&app.db, *demo_id, 30.0, false, 8) {
                Ok(report) => {
                    right.push(Line::from(""));
                    right.push(Line::from(report.entry.summary()));
                    right.push(Line::from(""));
                    for tick in report.review_ticks.iter().take(8) {
                        right.push(Line::from(format!(
                            "{} · {}",
                            tick.command, tick.reason
                        )));
                    }
                    if report.review_ticks.is_empty() {
                        right.push(Line::from(
                            "нет ранних неразменянных смертей в этом демо",
                        ));
                    }
                }
                Err(err) => right.push(Line::from(Span::styled(
                    err.short(),
                    Style::default().fg(Color::LightRed),
                ))),
            }
        }
    }
    right.push(Line::from(""));
    right.push(Line::from(
        "Импорт: `demo import samples/demo_mirage.json --player <ник>`",
    ));
    frame.render_widget(
        Paragraph::new(right)
            .block(block("Демки (↑↓/jk)"))
            .wrap(Wrap { trim: true }),
        chunks[1],
    );
}

fn draw_profiles(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let mut left: Vec<Line<'static>> = Vec::new();
    left.push(Line::from(Span::styled(
        "Профили",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if app.data.profiles.is_empty() {
        left.push(Line::from("нет профилей: `profile add cybershoke <ник|URL|SteamID64>`"));
        left.push(Line::from("и `profile add faceit <ник|URL>`"));
    } else {
        for (index, profile) in app.data.profiles.iter().enumerate() {
            let style = if index == app.selected[5].min(app.data.profiles.len().saturating_sub(1)) {
                Style::default().fg(Color::Black).bg(Color::LightCyan)
            } else if profile.is_active {
                Style::default().fg(Color::LightGreen)
            } else {
                Style::default()
            };
            left.push(Line::from(Span::styled(
                format!(
                    "{} {} {} · {}",
                    if profile.is_active { "●" } else { "○" },
                    profile.platform.as_str(),
                    profile.handle,
                    truncate(&profile.url, 40)
                ),
                style,
            )));
        }
    }
    left.push(Line::from(""));
    left.push(Line::from(Span::styled(
        "Окружение",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    left.push(Line::from(format!(
        "Часовой пояс: {} ({}) · граница дня {}:00",
        app.cfg.timezone_name,
        app.data.analysis.clock.offset_label(),
        app.cfg.day_boundary_hour
    )));
    left.push(Line::from(format!(
        "FACEIT_API_KEY: {}",
        if crate::sources::faceit::api_key().is_some() {
            "задан (бесплатный ключ)"
        } else {
            "не задан — доступны публичная страница и офлайн-импорт"
        }
    )));
    left.push(Line::from(format!(
        "Порог простоя: {} мин · напоминание о паузе: {} мин",
        app.cfg.idle_threshold_minutes, app.cfg.session_reminder_minutes
    )));
    left.push(Line::from(format!(
        "БД: профилей {} · снимков {} · активностей {} · матчей {} · демо {}",
        app.data.stats.profiles,
        app.data.stats.cs_snapshots,
        app.data.stats.cs_activities,
        app.data.stats.faceit_matches,
        app.data.stats.demos
    )));
    frame.render_widget(
        Paragraph::new(left)
            .block(block("Профили и окружение"))
            .wrap(Wrap { trim: true }),
        chunks[0],
    );

    let mut right: Vec<Line<'static>> = Vec::new();
    right.push(Line::from(Span::styled(
        "Сенса (дисциплина 30 дней)",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if app.data.sens_history.is_empty() {
        right.push(Line::from("не зафиксирована: `config set-sens 800 1.05`"));
    } else {
        for entry in app.data.sens_history.iter().rev().take(6) {
            right.push(Line::from(format!(
                "{} · DPI {} · sens {:.2} · eDPI {:.0}",
                fmt_day(entry.game_day),
                entry.dpi,
                entry.sens,
                entry.edpi
            )));
        }
        if !app.data.plan.sens.ok {
            right.push(Line::from(Span::styled(
                app.data.plan.sens.message.clone(),
                Style::default().fg(Color::Yellow),
            )));
        }
    }
    right.push(Line::from(""));
    right.push(Line::from(Span::styled(
        "Отчёты и бэкапы",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if let Some(path) = &app.data.last_export {
        right.push(Line::from(format!("последний экспорт: {path}")));
    } else {
        right.push(Line::from("e — сохранить Markdown-отчёт дня в data/exports"));
    }
    for (time, path, reason) in app.data.backups.iter().take(4) {
        right.push(Line::from(format!(
            "{} · {} · {}",
            app.data.analysis.clock.local_dt(*time),
            reason,
            truncate(path, 34)
        )));
    }
    right.push(Line::from(""));
    right.push(Line::from(Span::styled(
        "Формулы",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    right.push(Line::from("AVG = киллы / матчи · ADR = урон / раунды"));
    right.push(Line::from(
        "Entry Success = EK / (EK + FD) · Entry Diff = EK − FD",
    ));
    right.push(Line::from(
        "Traded Death = размены / первые смерти · Multi = (2k+3k+4k+5k) / раунды",
    ));
    frame.render_widget(
        Paragraph::new(right)
            .block(block("Сенса · отчёты · бэкапы"))
            .wrap(Wrap { trim: true }),
        chunks[1],
    );
}

fn truncate(raw: &str, width: usize) -> String {
    let cleaned = raw.trim();
    if cleaned.chars().count() <= width {
        return cleaned.to_string();
    }
    cleaned.chars().take(width.saturating_sub(1)).collect::<String>() + "…"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::MatchState;

    #[test]
    fn filter_cycles_and_matches() {
        let filter = MatchFilter::All;
        assert_eq!(filter.next(), MatchFilter::Wins);
        assert_eq!(filter.next().next().next().next(), MatchFilter::All);
        let sample = FaceitMatch {
            match_id: "1-a".to_string(),
            started_at: chrono::Utc::now(),
            finished_at: chrono::Utc::now() + ChronoDuration::minutes(40),
            map: "Mirage".to_string(),
            side_start: crate::models::Side::T,
            score: "13:9".to_string(),
            outcome: MatchOutcome::Win,
            kills: 20,
            assists: 4,
            deaths: 15,
            damage: 2000,
            rounds: 22,
            headshots: 8,
            multi_2k: 2,
            multi_3k: 1,
            multi_4k: 0,
            multi_5k: 0,
            entry_t: crate::models::EntryStats::new(4, 2, 2, 1),
            entry_ct: crate::models::EntryStats::new(4, 2, 2, 1),
            elo_before: Some(2000),
            elo_after: Some(2020),
            state: MatchState::Focused,
            source: "test".to_string(),
        };
        assert!(MatchFilter::All.allows(&sample));
        assert!(MatchFilter::Wins.allows(&sample));
        assert!(!MatchFilter::Losses.allows(&sample));
        assert!(!MatchFilter::Tilted.allows(&sample));
    }

    #[test]
    fn sparkline_handles_edges() {
        assert_eq!(sparkline(&[]), "—");
        assert_eq!(sparkline(&[0, 0, 0]), "▁▁▁");
        assert_eq!(sparkline(&[0, 3, 6]).chars().count(), 3);
        assert!(sparkline(&[0, 3, 6]).ends_with('█'));
    }

    #[test]
    fn bar_fills_proportionally() {
        assert_eq!(bar(0.0, 10.0, 4), "░░░░");
        assert_eq!(bar(10.0, 10.0, 4), "████");
        assert_eq!(bar(5.0, 10.0, 4), "██░░");
        assert_eq!(bar(1.0, 0.0, 4), "    ");
    }

    #[test]
    fn truncate_adds_ellipsis() {
        assert_eq!(truncate("Mirage", 10), "Mirage");
        assert_eq!(truncate("de_mirage_long_name", 8), "de_mira…");
    }

    #[test]
    fn tabs_and_titles_are_present() {
        assert_eq!(TABS.len(), 6);
        assert!(TABS[0].contains("Обзор"));
        assert!(TABS[5].contains("Профили"));
    }
}
