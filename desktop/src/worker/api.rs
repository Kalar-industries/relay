use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::priority::PriorityWriter;

const MAX_BODY: usize = 8 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    Rejected(u16),
    Status(u16),
    Transport(String),
    BadJson,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Rejected(code) => write!(f, "key rejected (HTTP {code})"),
            ApiError::Status(code) => write!(f, "HTTP {code}"),
            ApiError::Transport(reason) => write!(f, "{reason}"),
            ApiError::BadJson => write!(f, "bad JSON"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthFile {
    pub name: String,
    pub label: String,
    pub provider: String,
    pub priority: i32,
    pub disabled: bool,
    pub auth_index: Option<String>,
    pub account_id: Option<String>,
    pub status: AuthStatus,
    pub unavailable: bool,
    pub next_retry: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthStatus {
    Active,
    Error,
    Disabled,
    Pending,
    Refreshing,
    Other,
}

impl AuthStatus {
    fn parse(text: Option<&str>) -> AuthStatus {
        match text {
            Some("active") => AuthStatus::Active,
            Some("error") => AuthStatus::Error,
            Some("disabled") => AuthStatus::Disabled,
            Some("pending") => AuthStatus::Pending,
            Some("refreshing") => AuthStatus::Refreshing,
            _ => AuthStatus::Other,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum LoginStatus {
    Wait,
    Ok,
    Failed,
}

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    base: String,
    client_key: String,
    management_key: String,
}

enum Key {
    None,
    Client,
    Management,
}

impl Api {
    pub fn new(port: u16, client_key: String, management_key: String) -> Result<Api, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(REQUEST_TIMEOUT)
            .pool_max_idle_per_host(2)
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        Ok(Api {
            http,
            base: format!("http://127.0.0.1:{port}"),
            client_key,
            management_key,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        key: Key,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<(StatusCode, Vec<u8>), ApiError> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .timeout(timeout);
        request = match key {
            Key::None => request,
            Key::Client => request.bearer_auth(&self.client_key),
            Key::Management => request.bearer_auth(&self.management_key),
        };
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| ApiError::Transport(transport_reason(&e)))?;
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY as u64)
        {
            return Err(ApiError::Transport("response too large".into()));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| ApiError::Transport(transport_reason(&e)))?
        {
            if bytes.len() + chunk.len() > MAX_BODY {
                return Err(ApiError::Transport("response too large".into()));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((status, bytes))
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        key: Key,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, ApiError> {
        let (status, bytes) = self.send(method, path, key, body, timeout).await?;
        check(status)?;
        serde_json::from_slice(&bytes).map_err(|_| ApiError::BadJson)
    }

    pub async fn anonymous_models_status(&self) -> Result<u16, ApiError> {
        Ok(self
            .send(Method::GET, "/v1/models", Key::None, None, REQUEST_TIMEOUT)
            .await?
            .0
            .as_u16())
    }

    pub async fn models(&self) -> Result<Vec<String>, ApiError> {
        let reply = self
            .call(
                Method::GET,
                "/v1/models",
                Key::Client,
                None,
                REQUEST_TIMEOUT,
            )
            .await?;
        parse_models(&reply)
    }

    pub async fn auth_files(&self) -> Result<Vec<AuthFile>, ApiError> {
        let reply = self
            .call(
                Method::GET,
                "/v0/management/auth-files",
                Key::Management,
                None,
                REQUEST_TIMEOUT,
            )
            .await?;
        parse_auth_files(&reply)
    }

    pub async fn api_call(
        &self,
        auth_index: &str,
        url: &str,
        headers: &[(&str, String)],
    ) -> Result<(i64, String), ApiError> {
        let header: serde_json::Map<String, Value> = headers
            .iter()
            .map(|(name, value)| (name.to_string(), Value::String(value.clone())))
            .collect();
        let body = json!({"auth_index": auth_index, "method": "GET", "url": url, "header": header});
        let reply = self
            .call(
                Method::POST,
                "/v0/management/api-call",
                Key::Management,
                Some(body),
                UPSTREAM_TIMEOUT,
            )
            .await?;
        let status = reply
            .get("status_code")
            .and_then(Value::as_i64)
            .ok_or(ApiError::BadJson)?;
        let body = reply
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok((status, body))
    }

    pub async fn login_url(&self, path: &str) -> Result<(String, String), ApiError> {
        let reply = self
            .call(Method::GET, path, Key::Management, None, REQUEST_TIMEOUT)
            .await?;
        let field = |name: &str| {
            reply
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(ApiError::BadJson)
        };
        Ok((field("url")?, field("state")?))
    }

    pub async fn login_status(&self, state: &str) -> Result<LoginStatus, ApiError> {
        let path = format!("/v0/management/get-auth-status?state={state}");
        let reply = self
            .call(Method::GET, &path, Key::Management, None, REQUEST_TIMEOUT)
            .await?;
        Ok(match reply.get("status").and_then(Value::as_str) {
            Some("ok") => LoginStatus::Ok,
            Some("wait") => LoginStatus::Wait,
            _ => LoginStatus::Failed,
        })
    }
}

impl PriorityWriter for Api {
    async fn set_priority(&self, name: &str, priority: i32) -> Result<(), ApiError> {
        let body = json!({"name": name, "priority": priority});
        let (status, _) = self
            .send(
                Method::PATCH,
                "/v0/management/auth-files/fields",
                Key::Management,
                Some(body),
                REQUEST_TIMEOUT,
            )
            .await?;
        check(status)
    }
}

fn check(status: StatusCode) -> Result<(), ApiError> {
    match status.as_u16() {
        401 | 403 => Err(ApiError::Rejected(status.as_u16())),
        200..=299 => Ok(()),
        code => Err(ApiError::Status(code)),
    }
}

fn transport_reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "timed out".into()
    } else if error.is_connect() {
        "connection failed".into()
    } else {
        "request failed".into()
    }
}

pub fn parse_models(reply: &Value) -> Result<Vec<String>, ApiError> {
    let data = reply
        .get("data")
        .and_then(Value::as_array)
        .ok_or(ApiError::BadJson)?;
    let mut models: Vec<String> = data
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    models.sort();
    models.dedup();
    Ok(models)
}

pub fn parse_auth_files(reply: &Value) -> Result<Vec<AuthFile>, ApiError> {
    let files = reply
        .get("files")
        .and_then(Value::as_array)
        .ok_or(ApiError::BadJson)?;
    let text = |file: &Value, key: &str| {
        file.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut parsed: Vec<AuthFile> = files
        .iter()
        .filter_map(|file| {
            let name = text(file, "name")?;
            let label = text(file, "label")
                .or_else(|| text(file, "email"))
                .unwrap_or_else(|| name.clone());
            Some(AuthFile {
                label,
                provider: text(file, "provider").unwrap_or_default(),
                priority: file
                    .get("priority")
                    .and_then(Value::as_i64)
                    .and_then(|p| i32::try_from(p).ok())
                    .unwrap_or(0),
                disabled: file
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                auth_index: text(file, "auth_index"),
                account_id: file
                    .get("id_token")
                    .and_then(|token| text(token, "chatgpt_account_id")),
                status: AuthStatus::parse(file.get("status").and_then(Value::as_str)),
                unavailable: file
                    .get("unavailable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                next_retry: text(file, "next_retry_after")
                    .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
                    .map(|at| at.with_timezone(&Utc)),
                name,
            })
        })
        .collect();
    parsed.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_files_use_listed_fields_only() {
        let reply = json!({"files": [
            {"name": "b.json", "provider": "codex", "priority": 4, "auth_index": "9",
             "id_token": {"chatgpt_account_id": "acct-1"}, "email": "b@example.com", "path": "/secret",
             "status": "error", "status_message": "upstream said no", "unavailable": true,
             "next_retry_after": "2026-12-13T12:00:00Z"},
            {"name": "a.json", "provider": "claude", "label": "Work", "disabled": true},
            {"provider": "claude"}
        ]});
        let files = parse_auth_files(&reply).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "a.json");
        assert_eq!(files[0].label, "Work");
        assert!(files[0].disabled);
        assert_eq!(files[0].priority, 0);
        assert_eq!(files[1].label, "b@example.com");
        assert_eq!(files[1].account_id.as_deref(), Some("acct-1"));
        assert_eq!(files[1].auth_index.as_deref(), Some("9"));
        assert_eq!(files[1].priority, 4);
        assert_eq!(files[1].status, AuthStatus::Error);
        assert!(files[1].unavailable);
        assert_eq!(
            files[1].next_retry.map(|t| t.to_rfc3339()),
            Some("2026-12-13T12:00:00+00:00".into())
        );
        assert_eq!(files[0].status, AuthStatus::Other);
        assert!(!format!("{files:?}").contains("upstream said no"));
        assert_eq!(parse_auth_files(&json!({})), Err(ApiError::BadJson));
    }

    #[test]
    fn models_are_sorted_ids() {
        let reply = json!({"data": [{"id": "z"}, {"id": "a"}, {"id": "a"}, {"name": "x"}]});
        assert_eq!(parse_models(&reply).unwrap(), vec!["a", "z"]);
    }

    #[test]
    fn rejected_keys_are_distinct_from_errors() {
        assert_eq!(check(StatusCode::FORBIDDEN), Err(ApiError::Rejected(403)));
        assert_eq!(check(StatusCode::BAD_GATEWAY), Err(ApiError::Status(502)));
        assert_eq!(check(StatusCode::NO_CONTENT), Ok(()));
    }
}
