//! Единый тип ошибок приложения.
//!
//! Все слои (`db`, `sources`, `metrics`, `coach`, `reports`, `tui`) возвращают
//! `Result<T, AppError>`; конвертация через `From` реализована для всех
//! библиотечных ошибок, которые реально могут возникнуть.
//!
//! Сообщения `AppError::user_message()` — на русском языке, без технического шума:
//! они показываются пользователю в CLI/TUI, а полный контекст остаётся в `Display`.

use std::fmt;

/// Результат с ошибкой приложения.
pub type AppResult<T> = Result<T, AppError>;

/// Класс источника данных, нужен для аккуратных сообщений.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Cybershoke,
    Faceit,
}

impl SourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceKind::Cybershoke => "cybershoke",
            SourceKind::Faceit => "faceit",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            SourceKind::Cybershoke => "CYBERSHOKE",
            SourceKind::Faceit => "FACEIT",
        }
    }
}

/// Единая ошибка приложения.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Ошибка ввода-вывода (файлы, каталоги, backup-копии).
    #[error("ошибка файловой системы: {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// Ошибка SQLite.
    #[error("ошибка базы данных: {0}")]
    Db(#[from] rusqlite::Error),

    /// Ошибка чтения/записи JSON.
    #[error("ошибка JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// Ошибка CSV.
    #[error("ошибка CSV: {0}")]
    Csv(#[from] csv::Error),

    /// Сетевая ошибка: соединение, TLS, таймаут.
    #[error("сетевая ошибка ({source_kind}): {details}")]
    Network {
        source_kind: SourceKind,
        details: String,
    },

    /// HTTP-ответ с неожиданным кодом.
    #[error("HTTP {status} от {url} ({source_kind})")]
    Http {
        source_kind: SourceKind,
        status: u16,
        url: String,
    },

    /// Превышен лимит запросов (429/403 или локальный троттлинг).
    #[error("лимит запросов ({source_kind}): {details}")]
    RateLimit {
        source_kind: SourceKind,
        details: String,
    },

    /// Ошибка разбора HTML/JSON снимка или выгрузки.
    #[error("ошибка разбора {kind}: {details}")]
    Parse { kind: String, details: String },

    /// Нарушение бизнес-валидации (пользовательский ввод, конфиг, импорт).
    #[error("ошибка валидации: {0}")]
    Validation(String),

    /// Запрошенная сущность не найдена.
    #[error("не найдено: {0}")]
    NotFound(String),

    /// Ошибка конфигурации (неизвестный ключ, несовместимое значение).
    #[error("ошибка конфигурации: {0}")]
    Config(String),

    /// Ошибка часового пояса / границы игрового дня.
    #[error("ошибка часового пояса: {0}")]
    Timezone(String),

    /// Ошибка импорта демо/выгрузки (схема, обязательные поля, дубликаты).
    #[error("ошибка импорта: {0}")]
    Import(String),

    /// Внутренняя несогласованность данных (не должна возникать у пользователя).
    #[error("внутренняя ошибка: {0}")]
    Internal(String),
}

impl AppError {
    /// Ошибка ввода-вывода с контекстом (путь, операция).
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        AppError::Io {
            context: context.into(),
            source,
        }
    }

    pub fn network(source_kind: SourceKind, details: impl Into<String>) -> Self {
        AppError::Network {
            source_kind,
            details: details.into(),
        }
    }

    pub fn parse(kind: impl Into<String>, details: impl Into<String>) -> Self {
        AppError::Parse {
            kind: kind.into(),
            details: details.into(),
        }
    }

    pub fn validation(details: impl Into<String>) -> Self {
        AppError::Validation(details.into())
    }

    pub fn not_found(details: impl Into<String>) -> Self {
        AppError::NotFound(details.into())
    }

    pub fn config(details: impl Into<String>) -> Self {
        AppError::Config(details.into())
    }

    pub fn import(details: impl Into<String>) -> Self {
        AppError::Import(details.into())
    }

    pub fn internal(details: impl Into<String>) -> Self {
        AppError::Internal(details.into())
    }

    pub fn timezone(details: impl Into<String>) -> Self {
        AppError::Timezone(details.into())
    }

    /// Понятное пользователю сообщение на русском языке + подсказка «что делать».
    pub fn user_message(&self) -> String {
        match self {
            AppError::Io { context, source } => format!(
                "Не удалось выполнить операцию с файлами ({context}): {source}.\n\
                 Проверьте права на папку ./data/ и свободное место на диске."
            ),
            AppError::Db(err) => format!(
                "База данных вернула ошибку: {err}.\n\
                 Файл БД: ./data/cs_grind_os.sqlite3. Сделайте копию и попробуйте `cs_grind_os backup`."
            ),
            AppError::Json(err) => format!(
                "JSON не разобран: {err}.\n\
                 Проверьте структуру файла — примеры лежат в ./samples/."
            ),
            AppError::Csv(err) => format!("CSV не разобран: {err}."),
            AppError::Network {
                source_kind,
                details,
            } => format!(
                "Сеть недоступна для {}: {details}.\n\
                 Приложение работает офлайн: используйте `import {} <файл>` со сохранённым снимком профиля.",
                source_kind.title(),
                source_kind.as_str()
            ),
            AppError::Http {
                source_kind,
                status,
                url,
            } => format!(
                "{} ответил HTTP {status} на {url}.\n\
                 Если это 403/429 — сайт ограничил частоту; подождите и повторите, либо импортируйте сохранённый снимок.",
                source_kind.title()
            ),
            AppError::RateLimit {
                source_kind,
                details,
            } => format!(
                "Слишком частые запросы к {}: {details}.\n\
                 Увеличьте паузу: `cs_grind_os config set rate_limit_ms 3000`.",
                source_kind.title()
            ),
            AppError::Parse { kind, details } => format!(
                "Не удалось разобрать {kind}: {details}.\n\
                 Вёрстка сайта могла измениться — сохраните снимок профиля и используйте офлайн-импорт (./samples/)."
            ),
            AppError::Validation(details) => format!("Проверьте ввод: {details}"),
            AppError::NotFound(details) => format!("Не найдено: {details}"),
            AppError::Config(details) => format!("Проблема в конфигурации: {details}"),
            AppError::Timezone(details) => format!(
                "Проблема с часовым поясом: {details}.\n\
                 Задайте смещение явно: `cs_grind_os config set-tz Asia/Yekaterinburg`."
            ),
            AppError::Import(details) => format!("Импорт отклонён: {details}"),
            AppError::Internal(details) => format!(
                "Внутренняя ошибка: {details}. Это баг — сохраните ./data/ и сообщите о нём."
            ),
        }
    }

    /// Короткая однострочная метка для статус-строки TUI.
    pub fn short(&self) -> String {
        let full = self.to_string();
        let cut: String = full.chars().take(160).collect();
        cut
    }
}

impl From<std::io::Error> for AppError {
    fn from(source: std::io::Error) -> Self {
        AppError::Io {
            context: "операция ввода-вывода".to_string(),
            source,
        }
    }
}

/// Сетевые ошибки `reqwest` не конвертируются автоматически: у них нет источника
/// (CYBERSHOKE/FACEIT), поэтому `sources::http` всегда оборачивает их с явным
/// `SourceKind` — иначе сообщение пользователю указывало бы не на ту платформу.

/// Обёртка, чтобы `?` на `Result<_, AppError>` внутри замыканий с другим типом ошибки
/// оставался читаемым (используется в местах, где нам важен только текст).
impl AppError {
    pub fn context(self, prefix: impl fmt::Display) -> Self {
        match self {
            AppError::Validation(msg) => AppError::Validation(format!("{prefix}: {msg}")),
            AppError::Import(msg) => AppError::Import(format!("{prefix}: {msg}")),
            AppError::Parse { kind, details } => AppError::Parse {
                kind: format!("{prefix}/{kind}"),
                details,
            },
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_message_is_russian() {
        let err = AppError::validation("киллы не могут быть отрицательными");
        let msg = err.user_message();
        assert!(msg.contains("Проверьте ввод"));
        assert!(msg.contains("киллы"));
    }

    #[test]
    fn network_message_suggests_offline_import() {
        let err = AppError::network(SourceKind::Faceit, "DNS");
        let msg = err.user_message();
        assert!(msg.contains("import faceit"));
    }

    #[test]
    fn io_error_conversion_keeps_context() {
        let io = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let err: AppError = io.into();
        match err {
            AppError::Io { context, .. } => assert_eq!(context, "операция ввода-вывода"),
            other => panic!("ожидали Io, получили {other:?}"),
        }
    }

    #[test]
    fn short_is_truncated() {
        let long = "x".repeat(500);
        let err = AppError::Validation(long);
        assert!(err.short().chars().count() <= 160);
    }

    #[test]
    fn context_prefixes_validation() {
        let err = AppError::validation("пусто").context("import faceit");
        assert_eq!(err.to_string(), "ошибка валидации: import faceit: пусто");
    }
}
