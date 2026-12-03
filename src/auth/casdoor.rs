//! Casdoor authenticates people; PrivChat issues device-bound IM credentials.
//! Only the trusted application can exchange a Casdoor access token (service-key
//! gate in HTTP). A browser's OAuth state/nonce/PKCE transaction belongs to that
//! application. External tokens are never accepted directly on IM connections.

use std::{sync::Arc, time::Duration};

use casdoor_rust_sdk::{Claims, Client};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Semaphore;

use crate::error::{Result, ServerError};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasdoorConfig {
    pub endpoint: String,
    pub issuer: String,
    pub client_id: String,
    /// Read from this environment variable; never put the secret in TOML.
    pub client_secret_env: String,
    pub certificate_path: String,
    pub organization: String,
    pub application: String,
    /// Quoted internally after validating both identifiers.
    pub user_table: String,
    #[serde(default = "default_scope")]
    pub required_scope: String,
    #[serde(default = "default_concurrency")]
    pub max_inflight: usize,
}

impl std::fmt::Debug for CasdoorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CasdoorConfig")
            .field("issuer", &self.issuer)
            .field("organization", &self.organization)
            .field("user_table", &self.user_table)
            .finish_non_exhaustive()
    }
}

fn default_scope() -> String {
    "openid".into()
}
fn default_concurrency() -> usize {
    64
}

impl CasdoorConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        for value in [&self.endpoint, &self.issuer] {
            let url = url::Url::parse(value)?;
            anyhow::ensure!(
                url.scheme() == "https"
                    || (url.scheme() == "http"
                        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
                "Casdoor requires HTTPS (HTTP allowed only on loopback)"
            );
            anyhow::ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "invalid Casdoor URL"
            );
        }
        anyhow::ensure!(
            !self.client_id.is_empty()
                && !self.organization.is_empty()
                && !self.application.is_empty()
                && !self.client_secret_env.is_empty()
                && !self.certificate_path.is_empty(),
            "incomplete [account.oidc]"
        );
        anyhow::ensure!(
            (1..=4096).contains(&self.max_inflight),
            "invalid OIDC max_inflight"
        );
        self.quoted_table()?;
        Ok(())
    }

    pub fn quoted_table(&self) -> anyhow::Result<String> {
        quoted_user_table(&self.user_table)
    }
}

pub fn quoted_user_table(value: &str) -> anyhow::Result<String> {
    let parts: Vec<_> = value.split('.').collect();
    anyhow::ensure!(
        parts.len() == 2
            && parts[1] == "user"
            && parts[0].len() <= 63
            && !parts[0].is_empty()
            && parts[0]
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_lowercase() || (i > 0 && b.is_ascii_digit())),
        "user_table must name the physical Casdoor <schema>.user table"
    );
    Ok(format!("\"{}\".\"user\"", parts[0]))
}

pub struct CasdoorAuth {
    config: CasdoorConfig,
    client: Client,
    table: String,
    pool: Arc<PgPool>,
    inflight: Arc<Semaphore>,
    directory: Option<Arc<crate::repository::casdoor_directory::CasdoorDirectory>>,
}

impl CasdoorAuth {
    pub fn new(config: CasdoorConfig, pool: Arc<PgPool>) -> anyhow::Result<Self> {
        config.validate()?;
        let secret = std::env::var(&config.client_secret_env)?;
        anyhow::ensure!(!secret.is_empty(), "Casdoor client secret is empty");
        let certificate = std::fs::read_to_string(&config.certificate_path)?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let client = Client::new(
            config.endpoint.trim_end_matches('/'),
            &config.client_id,
            secret,
            certificate,
            &config.organization,
            &config.application,
        )
        .with_http_client(http);
        let table = config.quoted_table()?;
        let inflight = Arc::new(Semaphore::new(config.max_inflight));
        Ok(Self {
            config,
            client,
            table,
            pool,
            inflight,
            directory: None,
        })
    }

    pub fn with_directory(mut self,directory:Option<Arc<crate::repository::casdoor_directory::CasdoorDirectory>>) -> Self {
        self.directory=directory;
        self
    }

    /// The server pool resolves native user SQL to this physical Casdoor table.
    pub async fn check_directory(&self) -> Result<()> {
        if let Some(directory)=&self.directory {
            return directory.validate().await.map_err(|e|ServerError::Database(e.to_string()));
        }
        crate::repository::UserRepository::validate_directory(
            self.pool.as_ref(),
            &self.config.user_table,
        )
        .await
    }

    /// No identity creation or email/name matching: `sub` is the stable Casdoor id.
    pub async fn authenticate(&self, access_token: &str) -> Result<u64> {
        if access_token.is_empty() || access_token.len() > 65536 {
            return Err(ServerError::InvalidToken);
        }
        let permit = self.inflight.clone().try_acquire_owned().map_err(|_| {
            ServerError::RateLimit("OIDC authentication capacity reached; retry later".into())
        })?;
        let header =
            jsonwebtoken::decode_header(access_token).map_err(|_| ServerError::InvalidToken)?;
        if header.alg != jsonwebtoken::Algorithm::RS256 {
            return Err(ServerError::InvalidToken);
        }
        let client = self.client.clone();
        let token = access_token.to_owned();
        let (claims, _permit) =
            tokio::task::spawn_blocking(move || (client.parse_jwt_token(&token), permit))
                .await
                .map_err(|_| ServerError::Internal("OIDC verifier task failed".into()))?;
        let claims = claims.map_err(|_| ServerError::InvalidToken)?;
        validate_claims(&self.config, &claims, Utc::now().timestamp())?;
        // An offline JWT signature cannot prove the OAuth grant is still active.
        // This is only on login/exchange, never on the message hot path.
        let current = self
            .client
            .introspect_token(access_token, "access_token")
            .await
            .map_err(|_| {
                ServerError::ServiceUnavailable("Casdoor introspection unavailable".into())
            })?;
        if !current.active
            || current.sub != claims.sub
            || current.iss != self.config.issuer
            || current.exp <= Utc::now().timestamp() as u64
            || !current.aud.contains(&self.config.client_id)
        {
            return Err(ServerError::InvalidToken);
        }
        // Query the current authority, never trust status/name/userId from the JWT.
        if let Some(directory)=&self.directory {
            let user_id=directory.refresh_subject(&self.config.organization,&claims.sub).await
                .map_err(|e|ServerError::Database(e.to_string()))?.ok_or(ServerError::InvalidToken)?;
            if !directory.is_interactive(user_id).await.map_err(|e|ServerError::Database(e.to_string()))? {
                return Err(ServerError::InvalidToken);
            }
            return Ok(user_id);
        }
        let sql = format!(
            "SELECT user_id FROM {} WHERE owner=$1 AND id=$2
            AND NOT COALESCE(is_forbidden,false) AND NOT COALESCE(is_deleted,false)
            AND user_type=0 LIMIT 2",
            self.table
        );
        let ids: Vec<i64> = sqlx::query_scalar(&sql)
            .bind(&self.config.organization)
            .bind(&claims.sub)
            .fetch_all(self.pool.as_ref())
            .await
            .map_err(|_| ServerError::Database("Casdoor identity lookup failed".into()))?;
        match ids.as_slice() {
            [id] if *id > 0 => Ok(*id as u64),
            _ => Err(ServerError::InvalidToken),
        }
    }
}

fn validate_claims(config: &CasdoorConfig, claims: &Claims, now: i64) -> Result<()> {
    let audiences: Vec<&str> = match &claims.aud {
        serde_json::Value::String(value) => vec![value],
        serde_json::Value::Array(values)
            if values
                .iter()
                .all(|v| v.as_str().is_some_and(|s| !s.is_empty())) =>
        {
            values.iter().filter_map(|v| v.as_str()).collect()
        }
        _ => vec![],
    };
    if claims.iss != config.issuer
        || claims.sub.is_empty()
        || !audiences.contains(&config.client_id.as_str())
        || (audiences.len() > 1 && claims.azp != config.client_id)
        || (!claims.azp.is_empty() && claims.azp != config.client_id)
        || claims.token_type != "access-token"
        || claims.exp.is_none_or(|exp| exp <= now)
        || claims.nbf.is_some_and(|nbf| nbf > now)
        || claims.iat.is_none_or(|iat| iat > now)
        || (!config.required_scope.is_empty()
            && !claims
                .scope
                .split_whitespace()
                .any(|s| s == config.required_scope))
        || (!claims.user.owner.is_empty() && claims.user.owner != config.organization)
    {
        return Err(ServerError::InvalidToken);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> CasdoorConfig {
        CasdoorConfig {
            endpoint: "https://id.example.com".into(),
            issuer: "https://id.example.com".into(),
            client_id: "im".into(),
            client_secret_env: "CASDOOR_SECRET".into(),
            certificate_path: "cert.pem".into(),
            organization: "org".into(),
            application: "im".into(),
            user_table: "casdoor.user".into(),
            required_scope: "openid".into(),
            max_inflight: 64,
        }
    }
    fn claims() -> Claims {
        serde_json::from_value(
            serde_json::json!({"iss":"https://id.example.com", "sub":"stable-id",
            "aud":"im", "tokenType":"access-token", "scope":"openid profile", "exp":200, "iat":50}),
        )
        .unwrap()
    }
    #[test]
    fn accepts_access_tokens_with_exact_trust_contract() {
        assert!(validate_claims(&config(), &claims(), 100).is_ok());
    }
    #[test]
    fn rejects_wrong_issuer_audience_type_time_scope_and_owner() {
        for (key, value) in [
            ("iss", serde_json::json!("https://evil.example")),
            ("aud", serde_json::json!("other")),
            ("tokenType", serde_json::json!("refresh-token")),
            ("tokenType", serde_json::json!("id-token")),
            ("exp", serde_json::json!(100)),
            ("nbf", serde_json::json!(101)),
            ("iat", serde_json::json!(101)),
            ("scope", serde_json::json!("profile")),
            ("owner", serde_json::json!("other")),
            ("sub", serde_json::json!("")),
            ("azp", serde_json::json!("other")),
        ] {
            let mut data = serde_json::to_value(claims()).unwrap();
            data[key] = value;
            let candidate = serde_json::from_value(data).unwrap();
            assert!(
                validate_claims(&config(), &candidate, 100).is_err(),
                "{key}"
            );
        }
        let mut c = claims();
        c.exp = None;
        assert!(validate_claims(&config(), &c, 100).is_err());
        c = claims();
        c.aud = serde_json::json!(["im", "other"]);
        assert!(validate_claims(&config(), &c, 100).is_err());
        c.azp = "im".into();
        assert!(validate_claims(&config(), &c, 100).is_ok());
    }
    #[test]
    fn rejects_sql_injection_and_insecure_remote_endpoints() {
        let mut c = config();
        assert!(c.validate().is_ok());
        c.user_table = "casdoor.user;DROP TABLE users".into();
        assert!(c.validate().is_err());
        c = config();
        c.endpoint = "http://id.example.com".into();
        assert!(c.validate().is_err());
    }
}
