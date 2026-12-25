//! Общая обвязка HTTP-запросов.
//!
//! Требования, которые здесь выполняются:
//! * только бесплатные публичные страницы/эндпоинты;
//! * жёсткий таймаут, ограниченное число ретраев и пауза между запросами
//!   (чтобы не злить сайты и не грузить CPU/RAM);
//! * понятные русскоязычные ошибки (`AppError::Network`, `AppError::Http`,
//!   `AppError::RateLimit`);
//! * приложение остаётся офлайн-пригодным: сетевые ошибки — это `Result`, а не паника.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::Value;

use crate::error::{AppError, AppResult, SourceKind};
use crate::models::Config;

/// Пользовательский агент: честно представляемся утилитой, без маскировки под браузер.
pub const USER_AGENT: &str =
    "cs_grind_os/0.1.0 (local CS2 training tracker; +https://cybershoke.net)";

/// Политика запросов, собранная из конфига.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpPolicy {
    pub timeout: Duration,
    pub retries: u32,
    /// Минимальная пауза между двумя запросами внутри процесса.
    pub rate_limit: Duration,
    pub user_agent: String,
}

impl HttpPolicy {
    pub fn from_config(cfg: &Config) -> Self {
        HttpPolicy {
            timeout: Duration::from_secs(cfg.http_timeout_secs.clamp(5, 120)),
            retries: cfg.http_retries.min(8),
            rate_limit: Duration::from_millis(cfg.rate_limit_ms.min(30_000)),
            user_agent: USER_AGENT.to_string(),
        }
    }

    /// Для тестов и офлайн-режима.
    pub fn offline() -> Self {
        HttpPolicy {
            timeout: Duration::from_secs(5),
            retries: 0,
            rate_limit: Duration::from_millis(0),
            user_agent: USER_AGENT.to_string(),
        }
    }
}

static LAST_REQUEST: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

fn respect_rate_limit(policy: &HttpPolicy) {
    if policy.rate_limit.is_zero() {
        return;
    }
    let lock = LAST_REQUEST.get_or_init(|| Mutex::new(None));
    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(last) = *guard {
        let elapsed = last.elapsed();
        if elapsed < policy.rate_limit {
            std::thread::sleep(policy.rate_limit - elapsed);
        }
    }
    *guard = Some(Instant::now());
}

fn build_client(policy: &HttpPolicy) -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(policy.timeout)
        .user_agent(policy.user_agent.clone())
        .gzip(true)
        .build()
        .map_err(|err| AppError::internal(format!("не удалось создать HTTP-клиент: {err}")))
}

fn build_runtime() -> AppResult<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| AppError::internal(format!("не удалось создать tokio runtime: {err}")))
}

/// Загрузить текстовый ресурс с ретраями и троттлингом.
///
/// `accept` — заголовок `Accept`, `bearer` — необязательный токен
/// (используется только для бесплатного ключа FACEIT из окружения).
pub fn fetch_text(
    url: &str,
    kind: SourceKind,
    policy: &HttpPolicy,
    accept: &str,
    bearer: Option<&str>,
) -> AppResult<String> {
    let client = build_client(policy)?;
    let runtime = build_runtime()?;
    let accept = accept.to_string();
    let bearer = bearer.map(|token| token.to_string());
    runtime.block_on(async move {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            respect_rate_limit(policy);
            let mut request = client
                .get(url)
                .header(reqwest::header::ACCEPT, accept.clone())
                .header(reqwest::header::ACCEPT_LANGUAGE, "ru,en;q=0.8");
            if let Some(token) = bearer.as_ref() {
                request = request.bearer_auth(token);
            }
            match request.send().await {
                Ok(response) => {
                    let status = response.status();
                    if status.is_success() {
                        return response
                            .text()
                            .await
                            .map_err(|err| AppError::network(kind, format!("чтение ответа: {err}")));
                    }
                    let code = status.as_u16();
                    if (code == 429 || code == 403) && attempt <= policy.retries {
                        let wait = policy.rate_limit.as_millis().max(1_000) as u64 * attempt as u64;
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        continue;
                    }
                    if status.is_server_error() && attempt <= policy.retries {
                        let wait = policy.rate_limit.as_millis().max(500) as u64 * attempt as u64;
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        continue;
                    }
                    if code == 429 || code == 403 {
                        return Err(AppError::RateLimit {
                            source_kind: kind,
                            details: format!(
                                "HTTP {code} после {attempt} попыток — сайт ограничил доступ"
                            ),
                        });
                    }
                    return Err(AppError::Http {
                        source_kind: kind,
                        status: code,
                        url: url.to_string(),
                    });
                }
                Err(err) => {
                    if attempt <= policy.retries {
                        let wait = policy.rate_limit.as_millis().max(500) as u64 * attempt as u64;
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        continue;
                    }
                    return Err(AppError::network(
                        kind,
                        format!("{err} (попыток: {attempt})"),
                    ));
                }
            }
        }
    })
}

/// Загрузить JSON-ресурс.
pub fn fetch_json(
    url: &str,
    kind: SourceKind,
    policy: &HttpPolicy,
    bearer: Option<&str>,
) -> AppResult<Value> {
    let body = fetch_text(url, kind, policy, "application/json", bearer)?;
    serde_json::from_str(&body).map_err(|err| {
        AppError::parse(
            format!("JSON от {url}"),
            format!("{err}; первые символы ответа: {}", snippet(&body)),
        )
    })
}

fn snippet(body: &str) -> String {
    body.chars().take(120).collect::<String>().replace('\n', " ")
}

/// Текущее UTC-время с точностью до секунды (единая точка для тестируемости).
pub fn now() -> chrono::DateTime<Utc> {
    Utc::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_from_config_respects_limits() {
        let cfg = Config::default();
        let policy = HttpPolicy::from_config(&cfg);
        assert_eq!(policy.retries, cfg.http_retries);
        assert_eq!(policy.timeout.as_secs(), cfg.http_timeout_secs);
        assert_eq!(policy.rate_limit.as_millis() as u64, cfg.rate_limit_ms);
    }

    #[test]
    fn offline_policy_has_no_retries() {
        let policy = HttpPolicy::offline();
        assert_eq!(policy.retries, 0);
        assert!(policy.rate_limit.is_zero());
    }

    #[test]
    fn rate_limit_with_zero_pause_is_noop() {
        let policy = HttpPolicy::offline();
        let started = Instant::now();
        respect_rate_limit(&policy);
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn snippet_is_short_and_single_line() {
        let long = "a".repeat(500);
        assert!(snippet(&long).chars().count() <= 120);
        assert!(!snippet("a\nb").contains('\n'));
    }
}
