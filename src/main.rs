//! `cs_grind_os` — локальная CLI/TUI-система 30-дневного цикла развития игрока CS2.
//!
//! Точка входа: разбор CLI (`clap`), маршрутизация команд, запуск TUI.
//! Вся математика — в `metrics`, доступ к данным — в `db`, сеть — в `sources`.

mod coach;
mod db;
mod demo_import;
mod error;
mod metrics;
mod models;
mod reports;
mod sources;
mod tui;

use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use clap::{Args, Parser, Subcommand};

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::metrics::{detect_slump, MatchAggregate};
use crate::models::{
    fmt_day, fmt_f64, fmt_hms, parse_day, parse_timestamp, CsMode, EntryStats, FaceitMatch,
    GameClock, MatchOutcome, MatchState, Mistake, MistakeCategory, Platform, SensEntry, Side,
    SleepLog, WarmupSample, WarmupSource, CHALLENGE_DAYS, CHALLENGE_TARGET_KILLS,
};
use crate::reports::{
    export_matches_csv, export_matches_json, export_report, export_sessions_csv,
    load_context, plan_for_context, playtime_impact_lines, render_weekly_checkin, weekly_checkin,
    LoadedContext, ReportFormat, ReportScope,
};

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(
    name = "cs_grind_os",
    version,
    about = "Локальный 30-дневный цикл CS2: CYBERSHOKE DM (7500 киллов) + FACEIT матчи",
    long_about = "cs_grind_os — офлайн-первый трекер тренировок CS2.\n\
                  Профили CYBERSHOKE и FACEIT задаются параметром (URL/ник/SteamID64), \
                  данные хранятся в ./data/ (SQLite + JSON/CSV), а анализ, рекомендации и отчёты \
                  считаются локально, без платных API."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Инициализировать ./data, схему БД и 30-дневный цикл
    Init(InitArgs),
    /// Профили игрока (CYBERSHOKE / FACEIT)
    Profile {
        #[command(subcommand)]
        cmd: ProfileCmd,
    },
    /// Синхронизация с публичными страницами (бесплатно)
    Sync {
        #[command(subcommand)]
        cmd: SyncCmd,
    },
    /// Офлайн-импорт сохранённых снимков/выгрузок
    Import {
        #[command(subcommand)]
        cmd: ImportCmd,
    },
    /// Отчёт и состояние игрового дня
    Day(DayArgs),
    /// Разминка (ручная корректировка киллов)
    Warmup {
        #[command(subcommand)]
        cmd: WarmupCmd,
    },
    /// Матчи FACEIT
    Match {
        #[command(subcommand)]
        cmd: MatchCmd,
    },
    /// База ошибок
    Mistake {
        #[command(subcommand)]
        cmd: MistakeCmd,
    },
    /// Демо-разбор и `demo_gototick`
    Demo {
        #[command(subcommand)]
        cmd: DemoCmd,
    },
    /// Метрики, скользящие окна и недельный чек-ин
    Stats(StatsArgs),
    /// План рекомендаций на следующую сессию
    Coach(CoachArgs),
    /// Конфигурация (часовой пояс, сенса, лимиты)
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Сон и самочувствие
    Sleep {
        #[command(subcommand)]
        cmd: SleepCmd,
    },
    /// Экспорт отчётов (text/markdown/csv/json)
    Export(ExportArgs),
    /// Резервная копия базы
    Backup(BackupArgs),
    /// Интерактивный TUI
    Tui,
}

#[derive(Args, Debug)]
struct InitArgs {
    /// Дата старта цикла (YYYY-MM-DD). По умолчанию — сегодняшний игровой день
    #[arg(long)]
    start: Option<String>,
    /// Длительность цикла в днях
    #[arg(long, default_value_t = CHALLENGE_DAYS)]
    days: u32,
    /// Цель по DM-киллам за цикл
    #[arg(long, default_value_t = CHALLENGE_TARGET_KILLS)]
    target: u32,
    /// Перезапустить цикл с новой датой старта
    #[arg(long)]
    force: bool,
}

#[derive(Subcommand, Debug)]
enum ProfileCmd {
    /// Добавить профиль: profile add <cybershoke|faceit> <ник|URL|SteamID64>
    Add(ProfileAddArgs),
    /// Переключить активный профиль: profile use <cybershoke|faceit> <ник>
    Use(ProfileUseArgs),
    /// Список привязанных профилей
    List(ProfileListArgs),
}

#[derive(Args, Debug)]
struct ProfileAddArgs {
    /// Платформа: cybershoke или faceit
    platform: String,
    /// Ник, ссылка на профиль или SteamID64
    target: String,
    /// Отображаемое имя
    #[arg(long)]
    name: Option<String>,
    /// SteamID64 (если не удалось извлечь из ссылки)
    #[arg(long = "steam-id")]
    steam_id: Option<String>,
}

#[derive(Args, Debug)]
struct ProfileUseArgs {
    /// Платформа: cybershoke или faceit
    platform: String,
    /// Ник/handle профиля
    handle: String,
}

#[derive(Args, Debug)]
struct ProfileListArgs {
    /// Фильтр по платформе
    #[arg(long)]
    platform: Option<String>,
}

#[derive(Subcommand, Debug)]
enum SyncCmd {
    /// Скачать публичную страницу профиля CYBERSHOKE
    Cybershoke,
    /// Скачать историю матчей FACEIT (ключ FACEIT_API_KEY или публичная страница)
    Faceit(SyncFaceitArgs),
}

#[derive(Args, Debug)]
struct SyncFaceitArgs {
    /// Сколько последних матчей запросить
    #[arg(long, default_value_t = 20)]
    limit: usize,
}

#[derive(Subcommand, Debug)]
enum ImportCmd {
    /// Импорт снимка CYBERSHOKE (.json/.html)
    Cybershoke(ImportCybershokeArgs),
    /// Импорт выгрузки матчей FACEIT (.json/.csv)
    Faceit(ImportFaceitArgs),
}

#[derive(Args, Debug)]
struct ImportCybershokeArgs {
    /// Путь к снимку
    path: PathBuf,
    /// Режим по умолчанию, если в снимке его нет (DM, DM PRO, HSDM, Pistol DM, Retake, KZ, Bhop, Surf, AWP)
    #[arg(long)]
    default_mode: Option<String>,
}

#[derive(Args, Debug)]
struct ImportFaceitArgs {
    /// Путь к выгрузке
    path: PathBuf,
}

#[derive(Args, Debug)]
struct DayArgs {
    /// Дата игрового дня (YYYY-MM-DD), по умолчанию — сегодня
    #[arg(long)]
    date: Option<String>,
    /// Формат вывода: text | markdown | json | csv
    #[arg(long, default_value = "text")]
    format: String,
}

#[derive(Subcommand, Debug)]
enum WarmupCmd {
    /// Записать/перезаписать разминку дня
    Add(WarmupAddArgs),
}

#[derive(Args, Debug)]
struct WarmupAddArgs {
    /// Сколько DM-киллов набито в разминке
    #[arg(long)]
    kills: u32,
    /// Дата (YYYY-MM-DD), по умолчанию — сегодня
    #[arg(long)]
    date: Option<String>,
    /// Комментарий
    #[arg(long, default_value = "")]
    note: String,
}

#[derive(Subcommand, Debug)]
enum MatchCmd {
    /// Добавить матч вручную
    Add(MatchAddArgs),
    /// Список последних матчей
    List(MatchListArgs),
    /// Обновить тег состояния матча (focused/autopilot/tired/tilted)
    Tag(MatchTagArgs),
}

#[derive(Args, Debug)]
struct MatchAddArgs {
    /// ID матча FACEIT (если есть)
    #[arg(long, default_value = "")]
    id: String,
    /// Начало матча: RFC3339 или "YYYY-MM-DD HH:MM" (в UTC)
    #[arg(long)]
    start: String,
    /// Длительность в минутах (если не задан --end)
    #[arg(long, default_value_t = 45)]
    minutes: i64,
    /// Окончание матча (RFC3339 или "YYYY-MM-DD HH:MM")
    #[arg(long)]
    end: Option<String>,
    /// Карта: Mirage, Dust2, Inferno, Ancient, Anubis, Nuke, Train
    #[arg(long)]
    map: String,
    /// Счёт, например 13:9
    #[arg(long, default_value = "")]
    score: String,
    /// Исход: win | loss | draw
    #[arg(long, default_value = "win")]
    result: String,
    /// Киллы
    #[arg(long)]
    kills: u32,
    /// Смерти
    #[arg(long)]
    deaths: u32,
    /// Ассисты
    #[arg(long, default_value_t = 0)]
    assists: u32,
    /// Общий урон
    #[arg(long, default_value_t = 0)]
    damage: u32,
    /// Количество раундов
    #[arg(long, default_value_t = 0)]
    rounds: u32,
    /// Хедшоты
    #[arg(long, default_value_t = 0)]
    headshots: u32,
    /// Мультикиллы 2k (двойные)
    #[arg(long = "multi-2k", default_value_t = 0)]
    multi_2k: u32,
    /// Мультикиллы 3k (тройные)
    #[arg(long = "multi-3k", default_value_t = 0)]
    multi_3k: u32,
    /// Мультикиллы 4k (квадро)
    #[arg(long = "multi-4k", default_value_t = 0)]
    multi_4k: u32,
    /// Мультикиллы 5k (пента)
    #[arg(long = "multi-5k", default_value_t = 0)]
    multi_5k: u32,
    /// Энтри-статистика за T: "попытки,энтри-убийства,первые_смерти,размены"
    #[arg(long)]
    entry_t: Option<String>,
    /// Энтри-статистика за CT: "попытки,энтри-убийства,первые_смерти,размены"
    #[arg(long)]
    entry_ct: Option<String>,
    /// Сторона старта: T | CT
    #[arg(long, default_value = "T")]
    side: String,
    /// Elo до матча
    #[arg(long)]
    elo_before: Option<i32>,
    /// Elo после матча
    #[arg(long)]
    elo_after: Option<i32>,
    /// Состояние: focused | autopilot | tired | tilted
    #[arg(long, default_value = "focused")]
    state: String,
}

#[derive(Args, Debug)]
struct MatchListArgs {
    /// Сколько матчей показать
    #[arg(long, default_value_t = 10)]
    limit: usize,
    /// Только матчи конкретного игрового дня (YYYY-MM-DD)
    #[arg(long)]
    date: Option<String>,
}

#[derive(Args, Debug)]
struct MatchTagArgs {
    /// ID матча
    match_id: String,
    /// Состояние: focused | autopilot | tired | tilted
    state: String,
}

#[derive(Subcommand, Debug)]
enum MistakeCmd {
    /// Добавить ошибку по категории
    Add(MistakeAddArgs),
    /// Отметить ошибку исправленной
    Fix(MistakeFixArgs),
    /// Топ повторяющихся ошибок
    Top(MistakeTopArgs),
}

#[derive(Args, Debug)]
struct MistakeAddArgs {
    /// Категория: early_fire, spray_high, freeze_after_entry, dry_peek, close_range_panic, tilt_repeek
    category: String,
    #[arg(long, default_value = "")]
    map: String,
    #[arg(long)]
    round: Option<u32>,
    #[arg(long)]
    tick: Option<i64>,
    #[arg(long = "match", default_value = "")]
    match_ref: String,
    #[arg(long, default_value = "")]
    note: String,
    /// Дата (YYYY-MM-DD), по умолчанию — сегодня
    #[arg(long)]
    date: Option<String>,
}

#[derive(Args, Debug)]
struct MistakeFixArgs {
    /// ID ошибки
    id: i64,
}

#[derive(Args, Debug)]
struct MistakeTopArgs {
    /// Окно в днях
    #[arg(long, default_value_t = 7)]
    days: i64,
    /// Сколько категорий показать
    #[arg(long, default_value_t = 3)]
    limit: usize,
}

#[derive(Subcommand, Debug)]
enum DemoCmd {
    /// Импортировать демо-JSON
    Import(DemoImportArgs),
    /// Сгенерировать `demo_gototick` для разбора
    Ticks(DemoTicksArgs),
}

#[derive(Args, Debug)]
struct DemoImportArgs {
    /// Путь к демо-JSON
    path: PathBuf,
    /// Ник игрока в демо
    #[arg(long)]
    player: Option<String>,
    /// Окно «ранних» секунд раунда
    #[arg(long, default_value_t = 30.0)]
    window: f64,
    /// Включать выигранные раунды (по умолчанию только потерянные)
    #[arg(long = "all-rounds", conflicts_with = "lost_only")]
    all_rounds: bool,
    /// Явный режим «только потерянные раунды» (поведение по умолчанию)
    #[arg(long = "lost-only")]
    lost_only: bool,
    /// Максимум тиков в выводе
    #[arg(long, default_value_t = 20)]
    limit: usize,
    /// Записать найденные ошибки в базу
    #[arg(long = "save-mistakes")]
    save_mistakes: bool,
    /// Игровой день для записей ошибок
    #[arg(long)]
    date: Option<String>,
}

#[derive(Args, Debug)]
struct DemoTicksArgs {
    /// ID уже импортированного демо
    #[arg(long)]
    id: Option<i64>,
    /// Разобрать файл без импорта
    #[arg(long)]
    file: Option<PathBuf>,
    /// Ник игрока (для --file)
    #[arg(long)]
    player: Option<String>,
    #[arg(long, default_value_t = 30.0)]
    window: f64,
    #[arg(long = "all-rounds", conflicts_with = "lost_only")]
    all_rounds: bool,
    /// Явный режим «только потерянные раунды» (поведение по умолчанию)
    #[arg(long = "lost-only")]
    lost_only: bool,
    #[arg(long, default_value_t = 30)]
    limit: usize,
}

#[derive(Args, Debug)]
struct StatsArgs {
    /// Окно в днях для разбивки по дням
    #[arg(long, default_value_t = 7)]
    days: i64,
    /// Показать недельный чек-ин
    #[arg(long)]
    week: bool,
    /// Вывести JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct CoachArgs {
    /// Вывести JSON
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    /// Зафиксировать DPI/sens/eDPI на игровой день
    #[command(name = "set-sens")]
    SetSens(SensArgs),
    /// Установить часовой пояс (Asia/Yekaterinburg, UTC+5, +05:00)
    #[command(name = "set-tz")]
    SetTz(SetTzArgs),
    /// Установить произвольный ключ конфига
    Set(ConfigSetArgs),
    /// Показать значение ключа
    Get(ConfigGetArgs),
    /// Показать весь конфиг
    Show,
}

#[derive(Args, Debug)]
struct SensArgs {
    /// DPI мыши
    dpi: u32,
    /// Игровая сенса
    sens: f64,
    /// Комментарий
    #[arg(long, default_value = "")]
    note: String,
    /// Дата (YYYY-MM-DD), по умолчанию — сегодня
    #[arg(long)]
    date: Option<String>,
}

#[derive(Args, Debug)]
struct SetTzArgs {
    /// Имя зоны или смещение
    tz: String,
    /// Час границы игрового дня (0–23)
    #[arg(long)]
    boundary_hour: Option<u32>,
}

#[derive(Args, Debug)]
struct ConfigSetArgs {
    key: String,
    value: String,
}

#[derive(Args, Debug)]
struct ConfigGetArgs {
    key: String,
}

#[derive(Subcommand, Debug)]
enum SleepCmd {
    /// Записать ночь
    Add(SleepAddArgs),
    /// Показать последние ночи
    List(SleepListArgs),
}

#[derive(Args, Debug)]
struct SleepAddArgs {
    /// Отбой по местному времени, ЧЧ:ММ
    #[arg(long)]
    bed: String,
    /// Подъём по местному времени, ЧЧ:ММ
    #[arg(long)]
    wake: String,
    /// Дата подъёма (YYYY-MM-DD), по умолчанию — сегодня
    #[arg(long)]
    date: Option<String>,
    /// Самочувствие 1..5
    #[arg(long, default_value_t = 3)]
    wellbeing: u8,
    #[arg(long, default_value = "")]
    note: String,
}

#[derive(Args, Debug)]
struct SleepListArgs {
    #[arg(long, default_value_t = 7)]
    days: i64,
}

#[derive(Args, Debug)]
struct ExportArgs {
    /// Формат: text | markdown | json | csv
    #[arg(long, default_value = "markdown")]
    format: String,
    /// Период: day | week | matches | cycle
    #[arg(long, default_value = "day")]
    scope: String,
    /// Каталог вывода
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct BackupArgs {
    /// Причина копии (попадёт в имя файла)
    #[arg(long, default_value = "manual")]
    reason: String,
}

// ---------------------------------------------------------------------------
// Точка входа
// ---------------------------------------------------------------------------

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => {}
        Err(err) => {
            eprintln!("Ошибка: {}", err.user_message());
            std::process::exit(1);
        }
    }
}

fn run(cli: Cli) -> AppResult<()> {
    let mut db = Db::open_default()?;
    match cli.command {
        Commands::Init(args) => cmd_init(&db, args),
        Commands::Profile { cmd } => cmd_profile(&db, cmd),
        Commands::Sync { cmd } => cmd_sync(&mut db, cmd),
        Commands::Import { cmd } => cmd_import(&mut db, cmd),
        Commands::Day(args) => cmd_day(&db, args),
        Commands::Warmup { cmd } => cmd_warmup(&db, cmd),
        Commands::Match { cmd } => cmd_match(&mut db, cmd),
        Commands::Mistake { cmd } => cmd_mistake(&db, cmd),
        Commands::Demo { cmd } => cmd_demo(&mut db, cmd),
        Commands::Stats(args) => cmd_stats(&db, args),
        Commands::Coach(args) => cmd_coach(&db, args),
        Commands::Config { cmd } => cmd_config(&db, cmd),
        Commands::Sleep { cmd } => cmd_sleep(&db, cmd),
        Commands::Export(args) => cmd_export(&db, args),
        Commands::Backup(args) => cmd_backup(&db, args),
        Commands::Tui => tui::run(db),
    }
}

// ---------------------------------------------------------------------------
// init / profile
// ---------------------------------------------------------------------------

fn cmd_init(db: &Db, args: InitArgs) -> AppResult<()> {
    let cfg = db.load_config()?;
    let clock = cfg.clock()?;
    let start = match &args.start {
        Some(raw) => parse_day(raw)?,
        None => clock.game_day(Utc::now()),
    };
    let challenge = if args.force {
        db.restart_challenge(start, args.days, args.target)?
    } else {
        db.ensure_challenge(start, args.days, args.target)?
    };
    println!("Хранилище: {}", db.path().display());
    println!("Схема БД: v{}", db.schema_version()?);
    println!(
        "Цикл: {} — {} ({} дней), цель {} DM-киллов ({} в день)",
        fmt_day(challenge.started_on),
        fmt_day(challenge.end_day()),
        challenge.days,
        challenge.target_kills,
        challenge.daily_target()
    );
    println!(
        "Часовой пояс: {} ({}) · граница игрового дня {}:00",
        cfg.timezone_name,
        clock.offset_label(),
        cfg.day_boundary_hour
    );
    println!();
    println!("Дальше — первый тренировочный день:");
    println!("  1) cs_grind_os profile add cybershoke <ник|URL|SteamID64>");
    println!("  2) cs_grind_os profile add faceit <ник|URL>");
    println!("  3) cs_grind_os import cybershoke samples/cybershoke_snapshot.json --default-mode 'DM PRO'");
    println!("  4) cs_grind_os import faceit samples/faceit_export.json");
    println!("  5) cs_grind_os coach");
    println!("  6) cs_grind_os tui");
    Ok(())
}

fn cmd_profile(db: &Db, cmd: ProfileCmd) -> AppResult<()> {
    match cmd {
        ProfileCmd::Add(args) => {
            let platform = Platform::parse(&args.platform)?;
            let (handle, url, steam_id) = match platform {
                Platform::Cybershoke => {
                    let profile = sources::cybershoke::resolve_profile(&args.target)?;
                    let steam = args.steam_id.clone().or(profile.steam_id);
                    (profile.handle, profile.url, steam)
                }
                Platform::Faceit => {
                    let profile = sources::faceit::resolve_profile(&args.target)?;
                    (profile.handle, profile.url, args.steam_id.clone())
                }
            };
            let id = db.upsert_profile(
                platform,
                &handle,
                &url,
                steam_id.as_deref(),
                args.name.as_deref(),
            )?;
            println!(
                "Профиль #{} {} `{}` привязан: {}",
                id,
                platform.as_str(),
                handle,
                url
            );
            if let Some(profile) = db.active_profile(platform)? {
                println!("Активный профиль {}: {}", platform.as_str(), profile.label());
            }
        }
        ProfileCmd::Use(args) => {
            let platform = Platform::parse(&args.platform)?;
            db.activate_profile_by_handle(platform, &args.handle)?;
            println!(
                "Активный профиль {}: {}",
                platform.as_str(),
                args.handle
            );
        }
        ProfileCmd::List(args) => {
            let filter = match &args.platform {
                Some(raw) => Some(Platform::parse(raw)?),
                None => None,
            };
            let profiles = db.list_profiles(filter)?;
            if profiles.is_empty() {
                println!("Профилей нет. Добавьте: `profile add cybershoke <ник|URL|SteamID64>`");
                return Ok(());
            }
            println!("{:<12} {:<4} {:<24} {:<10} URL", "платформа", "акт", "ник", "steam");
            for profile in profiles {
                println!(
                    "{:<12} {:<4} {:<24} {:<10} {}",
                    profile.platform.as_str(),
                    if profile.is_active { "да" } else { "—" },
                    profile.handle,
                    profile.steam_id.clone().unwrap_or_else(|| "—".to_string()),
                    profile.url
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// sync / import
// ---------------------------------------------------------------------------

fn cmd_sync(db: &mut Db, cmd: SyncCmd) -> AppResult<()> {
    match cmd {
        SyncCmd::Cybershoke => {
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            let profile = db.require_active_profile(Platform::Cybershoke)?;
            println!("Запрос профиля: {}", profile.url);
            let snapshot = sources::cybershoke::fetch_snapshot(
                &sources::cybershoke::CsProfileRef {
                    handle: profile.handle.clone(),
                    url: profile.url.clone(),
                    steam_id: profile.steam_id.clone(),
                },
                &cfg,
            )?;
            let snapshot_id = db.record_cs_snapshot(
                profile.id,
                snapshot.fetched_at,
                &snapshot.source,
                &snapshot.format,
                &snapshot.raw,
                snapshot.activities.len(),
            )?;
            let outcome = db.insert_cs_activities(
                profile.id,
                Some(snapshot_id),
                &snapshot.activities,
                &clock,
            )?;
            println!(
                "{}",
                sources::cybershoke::snapshot_summary(&snapshot)
            );
            println!("Импорт активностей: {}", outcome.summary());
            print_rejected(&outcome.rejected);
        }
        SyncCmd::Faceit(args) => {
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            let profile = db.require_active_profile(Platform::Faceit)?;
            let reference = sources::faceit::FaceitProfileRef {
                handle: profile.handle.clone(),
                url: profile.url.clone(),
                player_id: None,
            };
            if sources::faceit::api_key().is_none() {
                println!(
                    "FACEIT_API_KEY не задан: используем публичную страницу (без энтри-статистики)."
                );
            }
            let fetch = sources::faceit::fetch_matches(&reference, &cfg, args.limit)?;
            let outcome = db.import_faceit_matches(profile.id, &fetch.matches, &clock)?;
            println!("{}", fetch.summary());
            for warning in &fetch.warnings {
                println!("  ! {warning}");
            }
            println!("Импорт матчей: {}", outcome.summary());
            print_rejected(&fetch.rejected);
            print_rejected(&outcome.rejected);
        }
    }
    Ok(())
}

fn cmd_import(db: &mut Db, cmd: ImportCmd) -> AppResult<()> {
    match cmd {
        ImportCmd::Cybershoke(args) => {
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            let profile = db.require_active_profile(Platform::Cybershoke)?;
            let default_mode = match &args.default_mode {
                Some(raw) => {
                    let mode = CsMode::parse(raw);
                    if mode == CsMode::Unknown {
                        return Err(AppError::validation(format!(
                            "неизвестный режим `{raw}` (DM, DM PRO, HSDM, Pistol DM, Retake, KZ, Bhop, Surf, AWP)"
                        )));
                    }
                    Some(mode)
                }
                None => None,
            };
            let hint = sources::cybershoke::CsProfileRef {
                handle: profile.handle.clone(),
                url: profile.url.clone(),
                steam_id: profile.steam_id.clone(),
            };
            let snapshot =
                sources::cybershoke::load_snapshot(&args.path, Some(&hint), default_mode)?;
            let snapshot_id = db.record_cs_snapshot(
                profile.id,
                snapshot.fetched_at,
                &snapshot.source,
                &snapshot.format,
                &snapshot.raw,
                snapshot.activities.len(),
            )?;
            let outcome =
                db.insert_cs_activities(profile.id, Some(snapshot_id), &snapshot.activities, &clock)?;
            println!("{}", sources::cybershoke::snapshot_summary(&snapshot));
            println!("Импорт активностей: {}", outcome.summary());
            print_rejected(&outcome.rejected);
        }
        ImportCmd::Faceit(args) => {
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            let profile = db.require_active_profile(Platform::Faceit)?;
            let hint = sources::faceit::FaceitProfileRef {
                handle: profile.handle.clone(),
                url: profile.url.clone(),
                player_id: None,
            };
            let fetch = sources::faceit::load_export(&args.path, Some(&hint))?;
            let outcome = db.import_faceit_matches(profile.id, &fetch.matches, &clock)?;
            println!("{}", fetch.summary());
            for warning in &fetch.warnings {
                println!("  ! {warning}");
            }
            println!("Импорт матчей: {}", outcome.summary());
            print_rejected(&fetch.rejected);
            print_rejected(&outcome.rejected);
        }
    }
    Ok(())
}

fn print_rejected(items: &[String]) {
    if items.is_empty() {
        return;
    }
    println!("  отклонено записей: {}", items.len());
    for item in items.iter().take(5) {
        println!("  × {item}");
    }
    if items.len() > 5 {
        println!("  … и ещё {}", items.len() - 5);
    }
}

// ---------------------------------------------------------------------------
// day / warmup
// ---------------------------------------------------------------------------

fn cmd_day(db: &Db, args: DayArgs) -> AppResult<()> {
    let context = load_context(db)?;
    let plan = plan_for_context(&context);
    let format = ReportFormat::parse(&args.format)?;
    let day = resolve_day(&context, args.date.as_deref())?;
    // Для CSV заголовок не печатаем: вывод можно направлять в файл как есть.
    if day != context.analysis.today && format != ReportFormat::Csv {
        println!(
            "Отчёт за {} (сегодня {})",
            fmt_day(day),
            fmt_day(context.analysis.today)
        );
    }
    let report = reports::render_day(&context.analysis, &plan, day, format)?;
    println!("{report}");
    Ok(())
}

fn cmd_warmup(db: &Db, cmd: WarmupCmd) -> AppResult<()> {
    match cmd {
        WarmupCmd::Add(args) => {
            let profile = db.require_active_profile(Platform::Cybershoke)?;
            let context = load_context(db)?;
            let day = resolve_day(&context, args.date.as_deref())?;
            if args.kills > 2_000 {
                return Err(AppError::validation(
                    "киллов за разминку не может быть больше 2000 — проверьте число",
                ));
            }
            let sample = WarmupSample {
                game_day: day,
                kills: args.kills,
                source: WarmupSource::Manual,
                note: args.note.clone(),
                created_at: Utc::now(),
            };
            db.upsert_warmup(&sample, profile.id)?;
            println!(
                "Разминка за {}: {} киллов{}",
                fmt_day(day),
                args.kills,
                if args.kills >= 150 {
                    " (полная)"
                } else {
                    " (неполная)"
                }
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// match
// ---------------------------------------------------------------------------

fn cmd_match(db: &mut Db, cmd: MatchCmd) -> AppResult<()> {
    match cmd {
        MatchCmd::Add(args) => {
            let profile = db.require_active_profile(Platform::Faceit)?;
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            let started_at = parse_timestamp(&args.start)?;
            let finished_at = match &args.end {
                Some(raw) => parse_timestamp(raw)?,
                None => started_at + chrono::Duration::minutes(args.minutes.max(1)),
            };
            let side_start = Side::parse(&args.side)
                .ok_or_else(|| AppError::validation("сторона старта: T или CT"))?;
            let state = MatchState::parse(&args.state)?;
            let map = sources::faceit::pretty_map(&args.map);
            if map.is_empty() || map == "—" {
                return Err(AppError::validation("укажите карту матча"));
            }
            let match_entry = FaceitMatch {
                match_id: args.id.clone(),
                started_at,
                finished_at,
                map,
                side_start,
                score: args.score.clone(),
                outcome: MatchOutcome::parse(&args.result),
                kills: args.kills,
                assists: args.assists,
                deaths: args.deaths,
                damage: args.damage,
                rounds: args.rounds,
                headshots: args.headshots,
                multi_2k: args.multi_2k,
                multi_3k: args.multi_3k,
                multi_4k: args.multi_4k,
                multi_5k: args.multi_5k,
                entry_t: parse_entry_arg(args.entry_t.as_deref(), "entry-t")?,
                entry_ct: parse_entry_arg(args.entry_ct.as_deref(), "entry-ct")?,
                elo_before: args.elo_before,
                elo_after: args.elo_after,
                state,
                source: "manual".to_string(),
            };
            match_entry.validate()?;
            let outcome = db.import_faceit_matches(profile.id, &[match_entry.clone()], &clock)?;
            if outcome.inserted == 0 {
                println!(
                    "Матч уже есть в базе (дубликат по ID/времени): {}",
                    match_entry.display_id()
                );
            } else {
                println!(
                    "Матч добавлен: {} · {} · {} · K/D {}/{} · {:.0} мин",
                    match_entry.display_id(),
                    match_entry.map,
                    match_entry.outcome.ru(),
                    match_entry.kills,
                    match_entry.deaths,
                    match_entry.net_seconds() as f64 / 60.0
                );
                let context = load_context(db)?;
                let view = context.analysis.day(clock.game_day(started_at));
                println!(
                    "Каток за {}: {} (лимит {})",
                    fmt_day(view.day),
                    view.match_count(),
                    context.config.daily_match_max
                );
                if view.match_count() > context.config.daily_match_max as usize {
                    println!(
                        "  ⚠ это {} катка за день — выше мягкого лимита {}",
                        view.match_count(),
                        context.config.daily_match_max
                    );
                }
            }
        }
        MatchCmd::List(args) => {
            let profile = db.require_active_profile(Platform::Faceit)?;
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            let mut matches = db.faceit_matches_recent(profile.id, args.limit.max(1) * 5)?;
            if let Some(raw) = &args.date {
                let day = parse_day(raw)?;
                matches.retain(|m| clock.game_day(m.started_at) == day);
            }
            matches.reverse();
            matches.truncate(args.limit.max(1));
            if matches.is_empty() {
                println!("Матчей нет. `sync faceit` или `import faceit <файл>`.");
                return Ok(());
            }
            println!(
                "{:<16} {:<12} {:<7} {:<6} {:>6} {:>5} {:>5} {:>6} {:>6} {}",
                "начало (лок)", "карта", "счёт", "исход", "K/D", "ADR", "HS", "entry", "эло", "статус"
            );
            for m in matches {
                let aggregate = MatchAggregate::from_matches(std::slice::from_ref(&m));
                println!(
                    "{:<16} {:<12} {:<7} {:<6} {:>3}/{:<2} {:>5.0} {:>5} {:>+6} {:>6} {}",
                    clock.local_dt(m.started_at),
                    truncate(&m.map, 12),
                    m.score,
                    short_outcome(m.outcome),
                    m.kills,
                    m.deaths,
                    aggregate.adr(),
                    m.headshots,
                    m.entry_t.diff() + m.entry_ct.diff(),
                    m.elo_after
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "—".to_string()),
                    m.state.as_str()
                );
            }
        }
        MatchCmd::Tag(args) => {
            let profile = db.require_active_profile(Platform::Faceit)?;
            let state = MatchState::parse(&args.state)?;
            db.update_match_state(profile.id, &args.match_id, state)?;
            println!("Матч {} помечен как {}", args.match_id, state.ru());
        }
    }
    Ok(())
}

fn parse_entry_arg(raw: Option<&str>, flag: &str) -> AppResult<EntryStats> {
    let raw = match raw {
        Some(value) => value.trim(),
        None => return Ok(EntryStats::default()),
    };
    if raw.is_empty() {
        return Ok(EntryStats::default());
    }
    let parts: Vec<&str> = raw
        .split(|c: char| c == ',' || c == '/' || c == ':' || c == ' ')
        .filter(|part| !part.trim().is_empty())
        .collect();
    if parts.len() != 4 {
        return Err(AppError::validation(format!(
            "--{flag}: ожидается четыре числа «попытки,энтри-убийства,первые_смерти,размены», получено `{raw}`"
        )));
    }
    let mut values = [0u32; 4];
    for (index, part) in parts.iter().enumerate() {
        values[index] = part.trim().parse::<u32>().map_err(|_| {
            AppError::validation(format!("--{flag}: `{part}` не является целым числом ≥ 0"))
        })?;
    }
    if values[1] > values[0] {
        return Err(AppError::validation(format!(
            "--{flag}: энтри-убийств больше, чем попыток"
        )));
    }
    Ok(EntryStats::new(values[0], values[1], values[2], values[3]))
}

fn short_outcome(outcome: MatchOutcome) -> &'static str {
    match outcome {
        MatchOutcome::Win => "поб.",
        MatchOutcome::Loss => "пор.",
        MatchOutcome::Draw => "ничья",
    }
}

// ---------------------------------------------------------------------------
// mistake
// ---------------------------------------------------------------------------

fn cmd_mistake(db: &Db, cmd: MistakeCmd) -> AppResult<()> {
    match cmd {
        MistakeCmd::Add(args) => {
            let context = load_context(db)?;
            let category = MistakeCategory::parse(&args.category)?;
            let day = resolve_day(&context, args.date.as_deref())?;
            let mistake = Mistake {
                id: 0,
                game_day: day,
                created_at: Utc::now(),
                category,
                map: args.map.clone(),
                round_no: args.round,
                tick: args.tick,
                match_ref: args.match_ref.clone(),
                note: args.note.clone(),
                fixed: false,
            };
            let id = db.add_mistake(&mistake)?;
            println!(
                "Ошибка #{} записана: {} ({}) за {}",
                id,
                category.as_str(),
                category.ru(),
                fmt_day(day)
            );
            let mistakes = db.mistakes_since(day.checked_sub_signed(chrono::Duration::days(7)).unwrap_or(day))?;
            let top = metrics::top_mistakes(&mistakes, 3);
            if let Some((top_category, count, _)) = top.first() {
                println!(
                    "Сейчас в топе: {} — {} раз(а) за 7 дней",
                    top_category.as_str(),
                    count
                );
            }
        }
        MistakeCmd::Fix(args) => {
            db.mark_mistake_fixed(args.id)?;
            println!("Ошибка #{} отмечена исправленной", args.id);
        }
        MistakeCmd::Top(args) => {
            let context = load_context(db)?;
            let mistakes = context.analysis.mistakes_window(args.days.max(1));
            let top = metrics::top_mistakes(&mistakes, args.limit.max(1));
            if top.is_empty() {
                println!(
                    "Ошибок за {} дней нет. Добавьте: `mistake add dry_peek --map Mirage`",
                    args.days
                );
                return Ok(());
            }
            println!("Топ ошибок за {} дней:", args.days);
            for (category, total, fixed) in top {
                println!(
                    "  {:<20} {:>3} раз(а) · исправлено {}",
                    category.as_str(),
                    total,
                    fixed
                );
            }
            println!(
                "Исправлено привычек всего: {}",
                metrics::fixed_habits(&mistakes)
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// demo
// ---------------------------------------------------------------------------

fn cmd_demo(db: &mut Db, cmd: DemoCmd) -> AppResult<()> {
    match cmd {
        DemoCmd::Import(args) => {
            let parsed = demo_import::parse_file(&args.path, args.player.as_deref())?;
            if parsed.file.player.clone().unwrap_or_default().trim().is_empty() {
                return Err(AppError::import(
                    "укажите игрока: `--player <ник>` или поле `player` в файле",
                ));
            }
            let lost_only = args.lost_only || !args.all_rounds;
            let report =
                demo_import::import_into_db(db, &parsed, args.window, lost_only, args.limit)?;
            println!("{}", report.summary());
            if !report.warnings.is_empty() {
                for warning in &report.warnings {
                    println!("  ! {warning}");
                }
            }
            println!("{}", report.entry.summary());
            println!();
            println!("Тики для разбора (в консоль CS2):");
            println!("{}", demo_import::ticks_to_console(&report.review_ticks));
            if args.save_mistakes && !report.review_ticks.is_empty() {
                let context = load_context(db)?;
                let day = resolve_day(&context, args.date.as_deref())?;
                let file = db.load_demo_file(report.demo_id)?;
                let player = file.player.clone().unwrap_or_default();
                let stored = demo_import::persist_suggested_mistakes(
                    db,
                    &file,
                    &report.review_ticks,
                    day,
                    &player,
                )?;
                println!("Записано ошибок в базу: {stored}");
            }
        }
        DemoCmd::Ticks(args) => {
            let (file, source_label) = match (args.id, args.file.as_ref()) {
                (Some(id), _) => {
                    let file = db.load_demo_file(id)?;
                    (file, format!("демо #{id}"))
                }
                (None, Some(path)) => {
                    let parsed = demo_import::parse_file(path, args.player.as_deref())?;
                    (parsed.file, path.display().to_string())
                }
                (None, None) => {
                    let demos = db.demo_files()?;
                    let (id, _, _, _, _) = demos.first().cloned().ok_or_else(|| {
                        AppError::not_found(
                            "нет импортированных демо: `demo import <файл.json> --player <ник>`",
                        )
                    })?;
                    let file = db.load_demo_file(id)?;
                    (file, format!("последнее демо #{id}"))
                }
            };
            let player = args
                .player
                .clone()
                .or_else(|| file.player.clone())
                .unwrap_or_default();
            if player.trim().is_empty() {
                return Err(AppError::import(
                    "в демо нет игрока — укажите `--player <ник>`",
                ));
            }
            let lost_only = args.lost_only || !args.all_rounds;
            let ticks =
                demo_import::review_ticks(&file, &player, args.window, lost_only, args.limit);
            println!(
                "{} · {} · игрок {} · тиков: {}",
                source_label,
                demo_import::demo_summary_line(&file),
                player,
                ticks.len()
            );
            println!("{}", demo_import::ticks_to_console(&ticks));
            let entry = demo_import::entry_stats_from_demo(&file, &player);
            println!("{}", entry.summary());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// stats / coach
// ---------------------------------------------------------------------------

fn cmd_stats(db: &Db, args: StatsArgs) -> AppResult<()> {
    let context = load_context(db)?;
    let plan = plan_for_context(&context);
    let analysis = &context.analysis;
    let today = analysis.today_view();
    let last7 = MatchAggregate::from_matches(&analysis.window_matches(7));
    let prev7 = MatchAggregate::from_matches(&analysis.previous_window_matches(7));
    let last30 = MatchAggregate::from_matches(&analysis.last_matches(30));
    let cycle = MatchAggregate::from_matches(&analysis.challenge_matches());
    let today_agg = MatchAggregate::from_matches(&today.matches);

    if args.json {
        let payload = serde_json::json!({
            "today": today_agg.summary_line(),
            "day": {
                "matches": today.match_count(),
                "dm_kills": today.totals.dm_kills,
                "faceit_net_seconds": today.totals.faceit.net_play_seconds,
                "total_seconds": today.totals.total_seconds,
            },
            "windows": {
                "last7": aggregate_payload(&last7),
                "prev7": aggregate_payload(&prev7),
                "last30_matches": aggregate_payload(&last30),
                "cycle": aggregate_payload(&cycle),
            },
            "progress": {
                "day_index": analysis.progress.day_index,
                "total_kills": analysis.progress.total_kills,
                "target_kills": analysis.progress.target_kills,
                "delta": analysis.progress.delta_kills,
                "streak": analysis.progress.streak_days,
                "forecast_close": analysis.progress.forecast_close.map(fmt_day),
            }
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("=== ОБЗОР ===");
    println!(
        "Игровой день: {} ({}) · цикл день {}/{} · стрик {} дн.",
        fmt_day(analysis.today),
        analysis.clock.day_label(analysis.today),
        analysis.progress.day_index,
        analysis.challenge.days,
        analysis.progress.streak_days
    );
    println!(
        "DM: сегодня {}/{} · всего {}/{} · {:+.0} к графику · прогноз закрытия {}",
        today.totals.dm_kills,
        analysis.challenge.daily_target(),
        analysis.progress.total_kills,
        analysis.progress.target_kills,
        analysis.progress.delta_kills as f64,
        analysis
            .progress
            .forecast_close
            .map(fmt_day)
            .unwrap_or_else(|| "нет данных".to_string())
    );
    println!(
        "FACEIT сегодня: {} катк(и) · чистое {} · паузы {} мин · всего с CYBERSHOKE {}",
        today.match_count(),
        fmt_hms(today.totals.faceit.net_play_seconds),
        today.totals.faceit.pause_seconds / 60,
        fmt_hms(today.totals.total_seconds)
    );
    if today.match_count() > context.config.daily_match_max as usize {
        println!(
            "  ⚠ {} катка за день: мягкий лимит {} превышен",
            today.match_count(),
            context.config.daily_match_max
        );
    }
    println!("  {}", today_agg.summary_line());
    println!();
    println!("=== ОКНА ===");
    for (label, aggregate) in [
        ("сегодня", &today_agg),
        ("7 дней", &last7),
        ("предыдущие 7 дней", &prev7),
        ("30 матчей", &last30),
        ("цикл", &cycle),
    ] {
        println!("{label:<20} {}", aggregate.summary_line());
    }
    println!();
    println!(
        "Entry Success {:.0}% · Attempt {:.0}% · EK/R {:.2} · Traded Death {:.0}% · Multi-kill {:.0}%",
        last7.entry_success_pct(),
        last7.entry_attempt_pct(),
        last7.entry_kills_per_round(),
        last7.traded_death_pct(),
        last7.multi_kill_impact()
    );
    let slump_baseline = if prev7.matches >= 5 {
        analysis.previous_window_matches(7)
    } else {
        analysis.last_matches(60)
    };
    let slump = detect_slump(&analysis.last_matches(30), &slump_baseline, 30);
    println!(
        "Детектор спада: {}",
        if slump.is_slump {
            format!("СПАД ({})", slump.signals.join("; "))
        } else {
            "без спада".to_string()
        }
    );
    println!();
    println!("=== ВЛИЯНИЕ ДЛИНЫ НАИГРЫША ===");
    for line in playtime_impact_lines(analysis) {
        println!("  {line}");
    }
    println!();
    println!("=== ПО ДНЯМ ({} дн.) ===", args.days);
    let mut printed = 0;
    for offset in 0..args.days.max(1) {
        let day = analysis
            .today
            .checked_sub_signed(chrono::Duration::days(offset));
        if let Some(day) = day {
            let view = analysis.day(day);
            if view.match_count() == 0 && view.totals.dm_kills == 0 {
                continue;
            }
            let aggregate = MatchAggregate::from_matches(&view.matches);
            println!(
                "  {} · катки {} · DM {} · AVG {:.1} · ADR {:.0} · Entry {:+} · время {}",
                fmt_day(day),
                view.match_count(),
                view.totals.dm_kills,
                aggregate.avg_kills(),
                aggregate.adr(),
                aggregate.entry_diff(),
                fmt_hms(view.totals.total_seconds)
            );
            printed += 1;
        }
    }
    if printed == 0 {
        println!("  нет данных: добавьте снимок CYBERSHOKE и матчи FACEIT");
    }
    if args.week {
        println!();
        let checkin = weekly_checkin(analysis, &plan);
        println!("{}", render_weekly_checkin(&checkin, false));
    }
    Ok(())
}

fn aggregate_payload(aggregate: &MatchAggregate) -> serde_json::Value {
    serde_json::json!({
        "matches": aggregate.matches,
        "avg": fmt_f64(aggregate.avg_kills(), 2),
        "kd": fmt_f64(aggregate.kd(), 2),
        "adr": fmt_f64(aggregate.adr(), 1),
        "hs_pct": fmt_f64(aggregate.hs_pct(), 1),
        "entry_diff": aggregate.entry_diff(),
        "entry_success_pct": fmt_f64(aggregate.entry_success_pct(), 1),
        "traded_death_pct": fmt_f64(aggregate.traded_death_pct(), 1),
        "multi_kill_impact": fmt_f64(aggregate.multi_kill_impact(), 1),
    })
}

fn cmd_coach(db: &Db, args: CoachArgs) -> AppResult<()> {
    let context = load_context(db)?;
    let plan = plan_for_context(&context);
    if args.json {
        let payload = serde_json::json!({
            "main_task": plan.main_task.as_str(),
            "task_reason": plan.task_reason,
            "drill": plan.drill,
            "warmup_kills": plan.warmup_kills,
            "warmup_max_minutes": plan.warmup_max_minutes,
            "daily_match_limit": plan.daily_match_limit,
            "anti_tilt": {
                "active": plan.anti_tilt.active,
                "reasons": plan.anti_tilt.reasons,
                "actions": plan.anti_tilt.actions,
            },
            "sens": {
                "ok": plan.sens.ok,
                "message": plan.sens.message,
            },
            "weekly_focus": plan.weekly_focus,
            "notes": plan.notes,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    println!("{}", plan.render());
    let today = context.analysis.today_view();
    println!();
    println!(
        "Сегодня: DM {}/{} · катки {} · {}",
        today.totals.dm_kills,
        context.analysis.challenge.daily_target(),
        today.match_count(),
        coach::daily_goal_line(&context.analysis, context.analysis.challenge.daily_target())
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// config / sleep / export / backup
// ---------------------------------------------------------------------------

fn cmd_config(db: &Db, cmd: ConfigCmd) -> AppResult<()> {
    match cmd {
        ConfigCmd::SetSens(args) => {
            let context = load_context(db)?;
            let day = resolve_day(&context, args.date.as_deref())?;
            let entry = SensEntry::new(day, args.dpi, args.sens, args.note.clone(), Utc::now())?;
            db.upsert_sens(&entry)?;
            println!(
                "Сенса зафиксирована ({}): DPI {} · sens {:.2} · eDPI {:.0}",
                fmt_day(day),
                entry.dpi,
                entry.sens,
                entry.edpi
            );
            let history = db.sens_between(
                day.checked_sub_signed(chrono::Duration::days(30)).unwrap_or(day),
                day,
            )?;
            let advice = coach::sens_advice(&history);
            println!("{}", advice.message);
            if !advice.ok {
                println!("  ⚠ изменение сенсы внутри цикла ломает мышечную память");
            }
        }
        ConfigCmd::SetTz(args) => {
            let offset = models::resolve_timezone_offset(&args.tz)?;
            db.set_config_value("timezone_name", &args.tz)?;
            if let Some(hour) = args.boundary_hour {
                db.set_config_value("day_boundary_hour", &hour.to_string())?;
            }
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            println!(
                "Часовой пояс: {} ({}), смещение {} мин, граница дня {}:00",
                cfg.timezone_name,
                clock.offset_label(),
                offset,
                cfg.day_boundary_hour
            );
        }
        ConfigCmd::Set(args) => {
            let cfg = db.set_config_value(&args.key, &args.value)?;
            let value = cfg
                .get_key(&args.key)
                .unwrap_or_else(|| args.value.clone());
            println!("{} = {}", args.key, value);
        }
        ConfigCmd::Get(args) => match db.get_config_value(&args.key)? {
            Some(value) => println!("{} = {}", args.key, value),
            None => {
                return Err(AppError::config(format!(
                    "ключ `{}` неизвестен. Доступно: {}",
                    args.key,
                    models::Config::KEYS.join(", ")
                )))
            }
        },
        ConfigCmd::Show => {
            let cfg = db.load_config()?;
            let clock = cfg.clock()?;
            println!("Часовой пояс: {} ({})", cfg.timezone_name, clock.offset_label());
            for (key, value) in cfg.to_pairs() {
                println!("  {key:<26} {value}");
            }
        }
    }
    Ok(())
}

fn cmd_sleep(db: &Db, cmd: SleepCmd) -> AppResult<()> {
    match cmd {
        SleepCmd::Add(args) => {
            let context = load_context(db)?;
            let clock = context.analysis.clock;
            let wake_day = resolve_day(&context, args.date.as_deref())?;
            let (bed_hour, bed_minute) = parse_hhmm(&args.bed, "--bed")?;
            let (wake_hour, wake_minute) = parse_hhmm(&args.wake, "--wake")?;
            let wake_at = local_to_utc(wake_day, wake_hour, wake_minute, &clock)?;
            let bed_date = if (bed_hour, bed_minute) >= (wake_hour, wake_minute) {
                wake_day
                    .checked_sub_signed(chrono::Duration::days(1))
                    .unwrap_or(wake_day)
            } else {
                wake_day
            };
            let bed_at = local_to_utc(bed_date, bed_hour, bed_minute, &clock)?;
            let duration_minutes = (wake_at - bed_at).num_minutes();
            let log = SleepLog {
                id: 0,
                game_day: clock.game_day(wake_at),
                bed_at,
                wake_at,
                duration_minutes,
                wellbeing: args.wellbeing.clamp(1, 5),
                note: args.note.clone(),
            };
            let id = db.add_sleep(&log)?;
            println!(
                "Сон #{}: {} → {} · {} ч {} мин · самочувствие {}",
                id,
                clock.local_dt(bed_at),
                clock.local_dt(wake_at),
                duration_minutes / 60,
                duration_minutes % 60,
                log.wellbeing
            );
            if duration_minutes < 420 {
                println!("  ⚠ меньше 7 часов: ограничьте катки и не меняйте сенсу");
            }
        }
        SleepCmd::List(args) => {
            let context = load_context(db)?;
            let clock = context.analysis.clock;
            let from = context
                .analysis
                .today
                .checked_sub_signed(chrono::Duration::days(args.days.max(1)))
                .unwrap_or(context.analysis.today);
            let logs = db.sleep_between(from, context.analysis.today)?;
            if logs.is_empty() {
                println!("Записей нет: `sleep add --bed 23:30 --wake 07:00`");
                return Ok(());
            }
            for log in logs {
                println!(
                    "{} · {} → {} · {} ч {} мин · самочувствие {}{}",
                    fmt_day(log.game_day),
                    clock.local_hm(log.bed_at),
                    clock.local_hm(log.wake_at),
                    log.duration_minutes / 60,
                    log.duration_minutes % 60,
                    log.wellbeing,
                    if log.note.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", log.note)
                    }
                );
            }
        }
    }
    Ok(())
}

fn cmd_export(db: &Db, args: ExportArgs) -> AppResult<()> {
    let context = load_context(db)?;
    let plan = plan_for_context(&context);
    let format = ReportFormat::parse(&args.format)?;
    let scope = ReportScope::parse(&args.scope)?;
    let dir = args
        .out
        .clone()
        .unwrap_or_else(reports::default_export_dir);
    let path = export_report(&context.analysis, &plan, scope, format, &dir)?;
    println!("Отчёт за {} ({}) сохранён: {}", scope.ru(), format.as_str(), path.display());
    let matches = context.analysis.last_matches(200);
    if !matches.is_empty() {
        let csv_path = export_matches_csv(&matches, &dir)?;
        let json_path = export_matches_json(&matches, &dir)?;
        println!("Матчи FACEIT: {} · {}", csv_path.display(), json_path.display());
    }
    let sessions = context.analysis.sessions.clone();
    if !sessions.is_empty() {
        let sessions_path = export_sessions_csv(&sessions, &context.analysis.clock, &dir)?;
        println!("Сессии CYBERSHOKE: {}", sessions_path.display());
    }
    let backups = db.backups()?;
    let profiles_path = reports::export_profiles_json(
        &context.analysis,
        &context.profiles,
        &backups,
        &context.sens_history,
        db.schema_version()?,
        &dir,
    )?;
    println!("Профили и окружение: {}", profiles_path.display());
    Ok(())
}

fn cmd_backup(db: &Db, args: BackupArgs) -> AppResult<()> {
    let path = db.backup(&args.reason)?;
    println!("Резервная копия: {}", path.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Общие помощники
// ---------------------------------------------------------------------------

fn resolve_day(context: &LoadedContext, raw: Option<&str>) -> AppResult<NaiveDate> {
    match raw {
        Some(value) => parse_day(value),
        None => Ok(context.analysis.today),
    }
}

fn parse_hhmm(raw: &str, flag: &str) -> AppResult<(u32, u32)> {
    let (hour, minute) = raw
        .split_once(':')
        .ok_or_else(|| AppError::validation(format!("{flag}: ожидается ЧЧ:ММ, получено `{raw}`")))?;
    let hour: u32 = hour
        .trim()
        .parse()
        .map_err(|_| AppError::validation(format!("{flag}: час `{hour}` не число")))?;
    let minute: u32 = minute
        .trim()
        .parse()
        .map_err(|_| AppError::validation(format!("{flag}: минуты `{minute}` не число")))?;
    if hour > 23 || minute > 59 {
        return Err(AppError::validation(format!(
            "{flag}: время `{raw}` вне диапазона 00:00–23:59"
        )));
    }
    Ok((hour, minute))
}

fn local_to_utc(
    day: NaiveDate,
    hour: u32,
    minute: u32,
    clock: &GameClock,
) -> AppResult<DateTime<Utc>> {
    let naive = day
        .and_hms_opt(hour.min(23), minute.min(59), 0)
        .ok_or_else(|| AppError::validation("некорректное локальное время"))?;
    let offset = clock.fixed_offset();
    let local = offset
        .from_local_datetime(&naive)
        .single()
        .ok_or_else(|| AppError::timezone("не удалось перевести локальное время в UTC"))?;
    Ok(local.with_timezone(&Utc))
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

    #[test]
    fn entry_arg_parsing() {
        let entry = parse_entry_arg(Some("5,3,2,1"), "entry-t").expect("валидная энтри");
        assert_eq!(entry.attempts, 5);
        assert_eq!(entry.kills, 3);
        assert_eq!(entry.first_deaths, 2);
        assert_eq!(entry.trades, 1);
        assert!(parse_entry_arg(None, "entry-t").is_ok());
        assert!(parse_entry_arg(Some(""), "entry-t").is_ok());
        assert!(parse_entry_arg(Some("5,3"), "entry-t").is_err());
        assert!(parse_entry_arg(Some("2,5,0,0"), "entry-t").is_err());
        assert!(parse_entry_arg(Some("a,b,c,d"), "entry-t").is_err());
    }

    #[test]
    fn hhmm_parsing() {
        assert_eq!(parse_hhmm("23:30", "--bed").unwrap(), (23, 30));
        assert_eq!(parse_hhmm("07:05", "--wake").unwrap(), (7, 5));
        assert!(parse_hhmm("24:00", "--bed").is_err());
        assert!(parse_hhmm("7", "--bed").is_err());
        assert!(parse_hhmm("aa:bb", "--bed").is_err());
    }

    #[test]
    fn local_to_utc_uses_offset() {
        let clock = GameClock::new(300, 4).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let utc = local_to_utc(day, 23, 30, &clock).unwrap();
        assert_eq!(utc, parse_timestamp("2026-01-05T18:30:00Z").unwrap());
        // 03:00 по Екатеринбургу = 22:00 UTC предыдущего дня
        let early = local_to_utc(day, 3, 0, &clock).unwrap();
        assert_eq!(early, parse_timestamp("2026-01-04T22:00:00Z").unwrap());
    }

    #[test]
    fn truncate_works() {
        assert_eq!(truncate("Mirage", 10), "Mirage");
        assert_eq!(truncate("de_mirage_long", 6), "de_mi…");
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
