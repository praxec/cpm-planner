//! OpenRouter / TypeSafe Jev configuration and the [`JudgmentModel`] seam
//! (P6, #26; TypeSafe-direct #149).
//!
//! [`LlmConfig::from_env`] reads the OpenRouter key and the Jev / generative
//! model settings (the `direct` provider). [`LlmConfig::typesafe_from_env`]
//! reads the TypeSafe key for `CPM_REVIEW_PROVIDER=typesafe`, which calls
//! TypeSafe's own API and never reads or sends the OpenRouter key. `Ok(None)`
//! means "no key configured": callers report `review_unavailable` rather
//! than silently falling back to another provider.
//!
//! [`JudgmentModel`] is the one async seam `plan.review` depends on, so the
//! review logic is testable with a fake. [`jev::JevJudge`] implements it with
//! `rig-typesafeai` pointed at OpenRouter's System One endpoint or at
//! TypeSafe's, and [`openrouter::chat_client`] builds the rig-core OpenRouter
//! chat client for future headless use.
//!
//! # Key hygiene
//!
//! The key lives in an [`ApiKey`] whose `Debug` is redacted and which has no
//! `Display`/`Serialize`. [`JudgmentError`] messages are scrubbed of the key
//! before they are built, so neither logs, errors, audit records nor tool
//! output can carry it.

pub mod command;
pub mod jev;
pub mod openrouter;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
pub use rig_typesafeai::types::{Answer, Question, Usage};

/// Environment variable holding the OpenRouter key.
pub const OPENROUTER_API_KEY_ENV: &str = "OPENROUTER_API_KEY";
/// Environment variable naming a file that holds the OpenRouter key.
pub const OPENROUTER_KEY_FILE_ENV: &str = "CPM_OPENROUTER_KEY_FILE";
/// Environment variable overriding the Jev model id.
pub const JEV_MODEL_ENV: &str = "CPM_JEV_MODEL";
/// Environment variable overriding the Jev endpoint URL.
pub const JEV_ENDPOINT_ENV: &str = "CPM_JEV_ENDPOINT";
/// Environment variable bounding every LLM network call, in seconds.
pub const LLM_TIMEOUT_ENV: &str = "CPM_LLM_TIMEOUT_SECS";
/// Environment variable naming the generative (chat) model.
pub const LLM_MODEL_ENV: &str = "CPM_LLM_MODEL";
/// TypeSafe key for Jev, read first by `CPM_REVIEW_PROVIDER=typesafe`.
pub const TYPESAFE_JEV_API_KEY_ENV: &str = "TYPESAFE_JEV_API_KEY";
/// General TypeSafe key, read when [`TYPESAFE_JEV_API_KEY_ENV`] is unset.
pub const TYPESAFE_API_KEY_ENV: &str = "TYPESAFE_API_KEY";
/// Environment variable naming a file that holds the TypeSafe key.
pub const TYPESAFE_KEY_FILE_ENV: &str = "CPM_TYPESAFE_KEY_FILE";
/// Environment variable overriding the TypeSafe API base URL.
pub const TYPESAFE_ENDPOINT_ENV: &str = "CPM_TYPESAFE_ENDPOINT";

/// Default Jev model on OpenRouter.
pub const DEFAULT_JEV_MODEL: &str = "typesafe/jev-1.13";
/// Default Jev endpoint: OpenRouter's System One route.
pub const DEFAULT_JEV_ENDPOINT: &str = "https://openrouter.ai/api/v1/systemone";
/// The only host (and its subdomains) the OpenRouter key is ever sent to.
pub const OPENROUTER_HOST: &str = "openrouter.ai";
/// Default TypeSafe API base URL.
pub const DEFAULT_TYPESAFE_BASE_URL: &str = "https://api.typesafe.ai/";
/// Jev's route under the TypeSafe base URL (`POST /v1/systemone`, as
/// `rig-typesafeai`'s `JevConfig` sends it).
pub const TYPESAFE_JEV_ROUTE: &str = "v1/systemone";
/// Default Jev model on TypeSafe's API (`rig-typesafeai`'s own default).
pub const DEFAULT_TYPESAFE_JEV_MODEL: &str = "jev-1.16.0";
/// The `provider` a review answered by OpenRouter reports.
pub const PROVIDER_DIRECT: &str = "direct";
/// The `provider` a review answered by TypeSafe's API reports.
pub const PROVIDER_TYPESAFE: &str = "typesafe";
/// `review_unavailable` reason for `CPM_REVIEW_PROVIDER=typesafe` without a
/// TypeSafe key.
pub const TYPESAFE_NO_KEY_REASON: &str = "no TypeSafe key configured: set TYPESAFE_JEV_API_KEY, \
     TYPESAFE_API_KEY or CPM_TYPESAFE_KEY_FILE (CPM_REVIEW_PROVIDER=typesafe never falls back to \
     OpenRouter)";
/// Longest accepted [`JEV_MODEL_ENV`] value, in chars.
pub const MAX_MODEL_ID_CHARS: usize = 128;
/// Longest provider-reported model id kept in a review, in chars.
pub const MAX_REPORTED_MODEL_CHARS: usize = 64;
/// Default per-call timeout, seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
/// Inclusive bounds for [`LLM_TIMEOUT_ENV`], seconds.
pub const TIMEOUT_SECS_RANGE: std::ops::RangeInclusive<u64> = 1..=300;
/// Default generative model: a commodity model, not a frontier vendor.
pub const DEFAULT_LLM_MODEL: &str = "deepseek/deepseek-v4.1-flash";

/// Redaction marker used wherever the key would otherwise appear.
pub const REDACTED: &str = "[redacted]";
/// Upper bound on [`JudgmentError::message`], in chars (it becomes tool output).
pub const MAX_ERROR_MESSAGE_CHARS: usize = 300;
/// Largest key file accepted, in bytes.
pub const MAX_KEY_FILE_BYTES: u64 = 4096;
/// Shortest key prefix treated as a leak when it ends a truncated excerpt.
const MIN_KEY_FRAGMENT_CHARS: usize = 8;

/// The provider key (OpenRouter's or TypeSafe's). `Debug` is redacted;
/// there is deliberately no `Display` or `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// The raw key. Every call site is a place the key can leak: only the
    /// HTTP clients should call this.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// `text` with every occurrence of the key replaced by [`REDACTED`].
    pub fn scrub(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.0, REDACTED)
        }
    }

    /// At most `max_chars` of `text`, safe to show: the WHOLE text is
    /// scrubbed first, then truncated, and a trailing key prefix of
    /// `MIN_KEY_FRAGMENT_CHARS` (8)+ chars (a key cut by the boundary, or a
    /// partial key in the input) is dropped.
    pub fn excerpt(&self, text: &str, max_chars: usize) -> String {
        let scrubbed = self.scrub(text);
        let mut out: Vec<char> = scrubbed.chars().take(max_chars).collect();
        let key: Vec<char> = self.0.chars().collect();
        let longest = key.len().min(out.len());
        if let Some(len) = (MIN_KEY_FRAGMENT_CHARS..=longest)
            .rev()
            .find(|&len| out[out.len() - len..] == key[..len])
        {
            out.truncate(out.len() - len);
        }
        out.into_iter().collect()
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Why the LLM configuration is unusable.
///
/// Neither `Display` nor `Debug` carries a variable's value or the key-file
/// path: a key pasted into the wrong variable must not reach a log. Each
/// message names the variable and the rule it breaks.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// `CPM_LLM_TIMEOUT_SECS` is not an integer in 1..=300. The value is not
    /// kept.
    #[error("{LLM_TIMEOUT_ENV} must be an integer number of seconds in 1..=300")]
    InvalidTimeout,
    /// `CPM_JEV_ENDPOINT` is not an acceptable URL. The value itself is not
    /// echoed (it may carry credentials).
    #[error(
        "{JEV_ENDPOINT_ENV} must be an https:// URL (http:// only for a loopback host) \
         without credentials: {reason}"
    )]
    InvalidEndpoint { reason: String },
    /// `CPM_JEV_MODEL` is not a plausible model id (at most
    /// [`MAX_MODEL_ID_CHARS`] chars of `[A-Za-z0-9._:/-]`), or it contains
    /// the configured key. The value is not kept.
    #[error("{JEV_MODEL_ENV} {reason}")]
    InvalidModel { reason: &'static str },
    /// `CPM_LLM_MODEL` names a frontier vendor this build refuses in favour
    /// of a commodity model. The id is kept: it already passed the model-id
    /// and key checks in `parse_model`.
    #[error("{LLM_MODEL_ENV} must name a commodity model, not a frontier vendor: {model}")]
    FrontierModel { model: String },
    /// `CPM_OPENROUTER_KEY_FILE` names something that cannot be used as a
    /// key file (missing, unreadable, not a regular file, too large). The
    /// path is not kept.
    #[error("{OPENROUTER_KEY_FILE_ENV}: key file cannot be read: {reason}")]
    KeyFile { reason: String },
    /// The key file was read but deliberately ignored. Distinct from "no key
    /// configured" so callers can say why. The path is not kept.
    #[error("{OPENROUTER_KEY_FILE_ENV}: key file ignored: {reason}")]
    KeyFileIgnored { reason: KeyFileIgnoredReason },
    /// The review provider settings are unusable. No value is kept.
    #[error("CPM_REVIEW_PROVIDER: {reason}")]
    InvalidReviewProvider { reason: &'static str },
    /// `CPM_REVIEW_PROVIDER` names no known provider. Kept distinct from
    /// [`ConfigError::InvalidReviewProvider`] so callers can report the
    /// provider as `disabled` without matching message text.
    #[error("CPM_REVIEW_PROVIDER: {UNKNOWN_REVIEW_PROVIDER_REASON}")]
    UnknownReviewProvider,
    /// `CPM_JEV_ENDPOINT` names a host other than OpenRouter's, which would
    /// receive the OpenRouter key. The value is not kept.
    #[error(
        "{JEV_ENDPOINT_ENV} must be an {OPENROUTER_HOST} URL: the OpenRouter key is never sent \
         to another host; for TypeSafe's own API set CPM_REVIEW_PROVIDER=typesafe"
    )]
    ForeignJevEndpoint,
    /// `CPM_TYPESAFE_ENDPOINT` is not an acceptable URL. The value is not
    /// echoed.
    #[error(
        "{TYPESAFE_ENDPOINT_ENV} must be an https:// URL (http:// only for a loopback host) \
         without credentials: {reason}"
    )]
    InvalidTypesafeEndpoint { reason: String },
    /// `CPM_TYPESAFE_KEY_FILE` cannot be used as a key file. The path is not
    /// kept.
    #[error("{TYPESAFE_KEY_FILE_ENV}: key file cannot be read: {reason}")]
    TypesafeKeyFile { reason: String },
    /// The TypeSafe key file was read but deliberately ignored. The path is
    /// not kept.
    #[error("{TYPESAFE_KEY_FILE_ENV}: key file ignored: {reason}")]
    TypesafeKeyFileIgnored { reason: KeyFileIgnoredReason },
}

/// Why an unknown `CPM_REVIEW_PROVIDER` value is refused.
pub const UNKNOWN_REVIEW_PROVIDER_REASON: &str = "must be direct, command or disabled";

impl ConfigError {
    /// A short `plan.review` `review_unavailable` reason naming the setting.
    /// It carries neither the key nor any path or raw value (only the
    /// variable name and the validation reason).
    pub fn review_reason(&self) -> String {
        match self {
            Self::InvalidTimeout => format!(
                "{LLM_TIMEOUT_ENV} invalid: must be an integer number of seconds in 1..=300"
            ),
            Self::InvalidEndpoint { reason } => format!("{JEV_ENDPOINT_ENV} invalid: {reason}"),
            Self::InvalidModel { reason } => format!("{JEV_MODEL_ENV} invalid: {reason}"),
            Self::FrontierModel { model } => {
                format!("{LLM_MODEL_ENV} refused frontier model: {model}")
            }
            Self::KeyFile { reason } => {
                format!("key file unreadable: {reason} ({OPENROUTER_KEY_FILE_ENV})")
            }
            Self::KeyFileIgnored { reason } => {
                format!("key file ignored: {reason} ({OPENROUTER_KEY_FILE_ENV})")
            }
            Self::InvalidReviewProvider { reason } => {
                format!("review provider invalid: {reason}")
            }
            Self::UnknownReviewProvider => {
                format!("review provider invalid: {UNKNOWN_REVIEW_PROVIDER_REASON}")
            }
            Self::ForeignJevEndpoint => format!(
                "{JEV_ENDPOINT_ENV} refused: the OpenRouter key is only sent to \
                 {OPENROUTER_HOST}; set CPM_REVIEW_PROVIDER=typesafe for TypeSafe's API"
            ),
            Self::InvalidTypesafeEndpoint { reason } => {
                format!("{TYPESAFE_ENDPOINT_ENV} invalid: {reason}")
            }
            Self::TypesafeKeyFile { reason } => {
                format!("key file unreadable: {reason} ({TYPESAFE_KEY_FILE_ENV})")
            }
            Self::TypesafeKeyFileIgnored { reason } => {
                format!("key file ignored: {reason} ({TYPESAFE_KEY_FILE_ENV})")
            }
        }
    }
}

/// Why a key file was ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFileIgnoredReason {
    /// Other users can read it (unix mode `o+r`); `chmod 600` to use it.
    WorldReadable,
    /// It holds only whitespace.
    Empty,
}

impl fmt::Display for KeyFileIgnoredReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WorldReadable => "world-readable",
            Self::Empty => "empty",
        })
    }
}

/// Jev settings for one provider (OpenRouter, the `direct` default, or
/// TypeSafe's own API). Only constructed when a key is configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmConfig {
    api_key: ApiKey,
    jev_model: String,
    jev_endpoint: String,
    timeout: Duration,
    llm_model: String,
    provider: &'static str,
}

impl LlmConfig {
    /// Settings for `api_key` with every other field at its default.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: ApiKey(api_key.into()),
            jev_model: DEFAULT_JEV_MODEL.to_string(),
            jev_endpoint: DEFAULT_JEV_ENDPOINT.to_string(),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            llm_model: DEFAULT_LLM_MODEL.to_string(),
            provider: PROVIDER_DIRECT,
        }
    }

    /// TypeSafe-direct settings for `api_key`: Jev's default TypeSafe model
    /// at [`DEFAULT_TYPESAFE_BASE_URL`]'s System One route.
    pub fn typesafe(api_key: impl Into<String>) -> Self {
        Self {
            jev_model: DEFAULT_TYPESAFE_JEV_MODEL.to_string(),
            jev_endpoint: format!("{DEFAULT_TYPESAFE_BASE_URL}{TYPESAFE_JEV_ROUTE}"),
            provider: PROVIDER_TYPESAFE,
            ..Self::new(api_key)
        }
    }

    /// [`Self::typesafe_from_lookup`] over the process environment.
    pub fn typesafe_from_env() -> Result<Option<Self>, ConfigError> {
        Self::typesafe_from_lookup(|name| std::env::var(name).ok())
    }

    /// The `CPM_REVIEW_PROVIDER=typesafe` settings. `Ok(None)` = no TypeSafe
    /// key ([`TYPESAFE_NO_KEY_REASON`]); the OpenRouter key variables are
    /// never read, so there is no fallback to OpenRouter.
    ///
    /// The key comes from `TYPESAFE_JEV_API_KEY`, else `TYPESAFE_API_KEY`,
    /// else the file named by `CPM_TYPESAFE_KEY_FILE` (same rules as the
    /// OpenRouter key file). The base URL is `CPM_TYPESAFE_ENDPOINT` (same
    /// URL rules as `CPM_JEV_ENDPOINT`), default
    /// [`DEFAULT_TYPESAFE_BASE_URL`], with [`TYPESAFE_JEV_ROUTE`] appended
    /// unless it already ends with it. `CPM_JEV_MODEL` and
    /// `CPM_LLM_TIMEOUT_SECS` apply; `CPM_JEV_ENDPOINT` does not.
    pub fn typesafe_from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let non_blank = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        let key = match non_blank(TYPESAFE_JEV_API_KEY_ENV)
            .or_else(|| non_blank(TYPESAFE_API_KEY_ENV))
        {
            Some(key) => Some(key.trim().to_string()),
            None => match non_blank(TYPESAFE_KEY_FILE_ENV) {
                Some(path) => read_key_file(Path::new(path.trim())).map_err(|e| match e {
                    KeyFileError::Unreadable(reason) => ConfigError::TypesafeKeyFile { reason },
                    KeyFileError::Ignored(reason) => ConfigError::TypesafeKeyFileIgnored { reason },
                })?,
                None => None,
            },
        };
        let timeout = match non_blank(LLM_TIMEOUT_ENV) {
            Some(raw) => parse_timeout(&raw)?,
            None => Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        };
        let endpoint = typesafe_endpoint(
            non_blank(TYPESAFE_ENDPOINT_ENV)
                .as_deref()
                .map_or(DEFAULT_TYPESAFE_BASE_URL, str::trim),
        )?;
        let Some(key) = key else {
            return Ok(None);
        };
        let config = Self::typesafe(key)
            .with_jev_endpoint(endpoint)
            .with_timeout(timeout);
        if non_blank(JEV_MODEL_ENV).is_some_and(|model| model.trim() != DEFAULT_TYPESAFE_JEV_MODEL)
        {
            return Err(ConfigError::InvalidModel {
                reason: "must be jev-1.16.0",
            });
        }
        Ok(Some(config))
    }

    /// Read the process environment. `Ok(None)` = no key configured.
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// [`Self::from_env`] over an arbitrary variable lookup (tests).
    ///
    /// The key comes from `OPENROUTER_API_KEY`, else from the file named by
    /// `CPM_OPENROUTER_KEY_FILE` (contents trimmed). A world-readable (unix)
    /// or empty key file is [`ConfigError::KeyFileIgnored`] (not logged here:
    /// the caller logs it once).
    /// A blank env key counts as absent. The endpoint is validated here:
    /// https, or http to a loopback host, with no credentials, and its host
    /// must be [`OPENROUTER_HOST`] or a subdomain: the OpenRouter key never
    /// goes to another host ([`ConfigError::ForeignJevEndpoint`]).
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let non_blank = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());

        let key = match non_blank(OPENROUTER_API_KEY_ENV) {
            Some(key) => Some(key.trim().to_string()),
            None => match non_blank(OPENROUTER_KEY_FILE_ENV) {
                Some(path) => read_key_file(Path::new(path.trim())).map_err(|e| match e {
                    KeyFileError::Unreadable(reason) => ConfigError::KeyFile { reason },
                    KeyFileError::Ignored(reason) => ConfigError::KeyFileIgnored { reason },
                })?,
                None => None,
            },
        };

        let timeout = match non_blank(LLM_TIMEOUT_ENV) {
            Some(raw) => parse_timeout(&raw)?,
            None => Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        };
        let jev_endpoint = match non_blank(JEV_ENDPOINT_ENV) {
            Some(raw) => openrouter_endpoint(raw.trim())?,
            None => DEFAULT_JEV_ENDPOINT.to_string(),
        };
        let Some(key) = key else {
            return Ok(None);
        };
        let mut config = Self::new(key)
            .with_jev_endpoint(jev_endpoint)
            .with_timeout(timeout);
        if let Some(model) = non_blank(JEV_MODEL_ENV) {
            config.jev_model = parse_model(model.trim(), &config.api_key)?;
        }
        if let Some(model) = non_blank(LLM_MODEL_ENV) {
            config.llm_model = parse_generative_model(model.trim(), &config.api_key)?;
        }
        Ok(Some(config))
    }

    /// Replace the Jev endpoint (complete URL including the route). Not
    /// validated: programmatic callers (tests) own it; the env path is
    /// validated by [`Self::from_lookup`].
    pub fn with_jev_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.jev_endpoint = endpoint.into();
        self
    }

    /// Replace the Jev model id.
    pub fn with_jev_model(mut self, model: impl Into<String>) -> Self {
        self.jev_model = model.into();
        self
    }

    /// Replace the per-call timeout. The env var is bounded to 1..=300 s;
    /// programmatic callers (tests) may pick any duration.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The provider key (redacted `Debug`).
    pub fn api_key(&self) -> &ApiKey {
        &self.api_key
    }

    /// The review provider these settings stand for: [`PROVIDER_DIRECT`]
    /// (OpenRouter) or [`PROVIDER_TYPESAFE`].
    pub fn review_provider(&self) -> &'static str {
        self.provider
    }

    /// The Jev model id.
    pub fn jev_model(&self) -> &str {
        &self.jev_model
    }

    /// The complete Jev endpoint URL.
    pub fn jev_endpoint(&self) -> &str {
        &self.jev_endpoint
    }

    /// Host of the Jev endpoint, from the parsed URL (see [`endpoint_host`]).
    pub fn jev_endpoint_host(&self) -> Option<String> {
        endpoint_host(&self.jev_endpoint)
    }

    /// The bound applied to every network call.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The generative (chat) model id.
    pub fn llm_model(&self) -> &str {
        &self.llm_model
    }
}

fn parse_timeout(raw: &str) -> Result<Duration, ConfigError> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|secs| TIMEOUT_SECS_RANGE.contains(secs))
        .map(Duration::from_secs)
        .ok_or(ConfigError::InvalidTimeout)
}

/// A model id: 1..=[`MAX_MODEL_ID_CHARS`] chars of `[A-Za-z0-9._:/-]`, not
/// containing `key`.
fn parse_model(raw: &str, key: &ApiKey) -> Result<String, ConfigError> {
    let invalid = |reason| Err(ConfigError::InvalidModel { reason });
    if raw.chars().count() > MAX_MODEL_ID_CHARS {
        return invalid("must be at most 128 characters");
    }
    if !raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
    {
        return invalid("may only contain A-Z a-z 0-9 . _ : / -");
    }
    if !key.expose().is_empty() && raw.contains(key.expose()) {
        return invalid("must not contain the API key");
    }
    Ok(raw.to_string())
}

/// Validate a [`LLM_MODEL_ENV`] value and refuse frontier vendors:
/// cpm-planner's own policy is to generate with commodity models only.
/// `openai/gpt-oss*` (open weights) is the one `openai/` exception.
fn parse_generative_model(raw: &str, key: &ApiKey) -> Result<String, ConfigError> {
    let model = parse_model(raw, key)?;
    if frontier_vendor(&model).is_some() {
        return Err(ConfigError::FrontierModel { model });
    }
    Ok(model)
}

/// The frontier vendor prefix `model` belongs to, if any.
fn frontier_vendor(model: &str) -> Option<&'static str> {
    if model.starts_with("openai/gpt-oss") {
        return None;
    }
    ["anthropic/", "openai/", "google/", "x-ai/", "xai/"]
        .into_iter()
        .find(|prefix| model.starts_with(prefix))
}

/// Validate a `CPM_JEV_ENDPOINT` value: [`parse_endpoint`]'s URL rules,
/// and a host that is [`OPENROUTER_HOST`] or one of its subdomains.
fn openrouter_endpoint(raw: &str) -> Result<String, ConfigError> {
    let url = parse_endpoint(raw).map_err(|reason| ConfigError::InvalidEndpoint { reason })?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    if host == OPENROUTER_HOST || host.ends_with(&format!(".{OPENROUTER_HOST}")) {
        Ok(raw.to_string())
    } else {
        Err(ConfigError::ForeignJevEndpoint)
    }
}

/// The complete TypeSafe Jev endpoint for the base URL `raw`
/// ([`parse_endpoint`]'s rules): `raw` itself when its path already ends
/// with [`TYPESAFE_JEV_ROUTE`], else `raw` joined with that route.
fn typesafe_endpoint(raw: &str) -> Result<String, ConfigError> {
    let invalid = |reason: String| ConfigError::InvalidTypesafeEndpoint { reason };
    let mut url = parse_endpoint(raw).map_err(invalid)?;
    if !matches!(
        (url.scheme(), url.host_str()),
        ("https", Some("api.typesafe.ai" | "api.us.typesafe.ai"))
            | ("http", Some("localhost" | "127.0.0.1" | "[::1]"))
    ) || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "use an approved TypeSafe origin or a loopback fixture".to_owned(),
        ));
    }
    if url
        .path()
        .trim_end_matches('/')
        .ends_with(TYPESAFE_JEV_ROUTE)
    {
        return Ok(raw.to_string());
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    url.join(TYPESAFE_JEV_ROUTE)
        .map(String::from)
        .map_err(|e| invalid(e.to_string()))
}

/// An https URL, or http to a loopback host, with no credentials. The
/// error is a reason that never echoes the input.
fn parse_endpoint(raw: &str) -> Result<url::Url, String> {
    // url's ParseError messages are generic ("invalid port number") and
    // never echo the input.
    let url = url::Url::parse(raw).map_err(|e| e.to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in the URL are not allowed".to_string());
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err("missing host".to_string()),
    };
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback => Ok(url),
        "http" => Err("http:// is only allowed for a loopback host".to_string()),
        _ => Err("unsupported scheme".to_string()),
    }
}

/// Why a key file cannot supply a key; mapped to the provider's own
/// [`ConfigError`] variant so the message names the right variable.
enum KeyFileError {
    Unreadable(String),
    Ignored(KeyFileIgnoredReason),
}

/// Read and trim the key file. It must be a regular file of at most
/// [`MAX_KEY_FILE_BYTES`]; a world-readable (unix) or empty file is
/// ignored. Nothing is logged here (the caller logs the error once); errors
/// carry neither the path nor the key.
fn read_key_file(path: &Path) -> Result<Option<String>, KeyFileError> {
    use std::io::Read;
    let key_file_error = KeyFileError::Unreadable;
    let io_error = |e: std::io::Error| key_file_error(e.kind().to_string());
    let ignored = KeyFileError::Ignored;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Non-blocking open so a FIFO cannot hang startup; the handle is then
    // checked to be a regular file, so the file checked is the file read.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    if !metadata.is_file() {
        return Err(key_file_error("not a regular file".to_string()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o004 != 0 {
            return Err(ignored(KeyFileIgnoredReason::WorldReadable));
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_KEY_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_KEY_FILE_BYTES {
        return Err(key_file_error(format!(
            "larger than {MAX_KEY_FILE_BYTES} bytes"
        )));
    }
    let contents =
        String::from_utf8(bytes).map_err(|_| key_file_error("not valid UTF-8".to_string()))?;
    let key = contents.trim();
    if key.is_empty() {
        return Err(ignored(KeyFileIgnoredReason::Empty));
    }
    Ok(Some(key.to_string()))
}

/// Jev's answers to one batched evaluation.
#[derive(Debug, Clone)]
pub struct Decisions {
    /// One answer per question id, keyed exactly as asked.
    pub answers: BTreeMap<String, Answer>,
    /// The model id the provider reports having used.
    pub model: String,
    /// Token accounting when the provider reports it.
    pub usage: Option<Usage>,
}

/// Failure class of a [`JudgmentError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JudgmentErrorKind {
    /// The provider rejected the key (401/403).
    Unauthorized,
    /// The provider throttled the call (429).
    RateLimited,
    /// No reply within `CPM_LLM_TIMEOUT_SECS`.
    Timeout,
    /// Any other provider-side failure (5xx, other non-success statuses).
    Upstream,
    /// The reply arrived but does not decode or does not answer the request.
    Decode,
    /// No reply: connection refused/reset, DNS, TLS.
    Transport,
    /// The questions or state were rejected locally before sending.
    InvalidRequest,
    /// A delegated review adapter declined to answer.
    Refused,
}

impl JudgmentErrorKind {
    /// Stable snake_case name used in `review_unavailable` reasons.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::RateLimited => "rate_limited",
            Self::Timeout => "timeout",
            Self::Upstream => "upstream",
            Self::Decode => "decode",
            Self::Transport => "transport",
            Self::InvalidRequest => "invalid_request",
            Self::Refused => "refused",
        }
    }
}

impl fmt::Display for JudgmentErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A classed judgment failure. `message` never contains the key, is at most
/// [`MAX_ERROR_MESSAGE_CHARS`] chars, and carries only a short reason (an
/// HTTP status, a decode reason) — never the upstream body.
///
/// The fields are private and the only constructor,
/// [`JudgmentError::scrubbed`], scrubs the message of the key, so no caller
/// can build an error carrying it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct JudgmentError {
    kind: JudgmentErrorKind,
    message: String,
}

impl JudgmentError {
    /// Build an error from text that holds no secret, cut to
    /// [`MAX_ERROR_MESSAGE_CHARS`].
    pub fn new(kind: JudgmentErrorKind, message: impl AsRef<str>) -> Self {
        Self {
            kind,
            message: message
                .as_ref()
                .chars()
                .take(MAX_ERROR_MESSAGE_CHARS)
                .collect(),
        }
    }

    /// Build an error whose message is [`ApiKey::excerpt`]ed: scrubbed of
    /// `key`, then cut to [`MAX_ERROR_MESSAGE_CHARS`].
    pub fn scrubbed(kind: JudgmentErrorKind, message: impl AsRef<str>, key: &ApiKey) -> Self {
        Self {
            kind,
            message: key.excerpt(message.as_ref(), MAX_ERROR_MESSAGE_CHARS),
        }
    }

    /// The failure class.
    pub fn kind(&self) -> JudgmentErrorKind {
        self.kind
    }

    /// A safe, human-readable detail.
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// A calibrated-judgment model: one batched call answering runtime-defined
/// questions about one shared state.
#[async_trait]
pub trait JudgmentModel: Send + Sync {
    /// Ask every question in `questions` about `state` in a single call.
    async fn decide(
        &self,
        state: serde_json::Value,
        questions: BTreeMap<String, Question>,
    ) -> Result<Decisions, JudgmentError>;

    /// Host of the endpoint this model calls, for the review report. `None`
    /// when unknown (fakes) or unparseable.
    fn endpoint_host(&self) -> Option<String> {
        None
    }

    /// The model id this judge is configured to ask, for audit records when
    /// the provider never reported one. `None` when unknown (fakes).
    fn model_id(&self) -> Option<String> {
        None
    }

    /// The review provider this judge stands for, recorded in every review
    /// it answers: `direct` (this process calls OpenRouter; the default),
    /// `typesafe` (this process calls TypeSafe's API) or `command` (an
    /// operator-supplied adapter answers).
    fn provider(&self) -> &'static str {
        "direct"
    }
}

/// Host of `endpoint` as [`url::Url`] parses it (lower-cased, no port,
/// userinfo, path or query). `None` when it does not parse or has no host.
pub fn endpoint_host(endpoint: &str) -> Option<String> {
    url::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
}
