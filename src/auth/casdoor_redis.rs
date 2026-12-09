//! Casdoor mobile access records are authoritative; IM keeps its device state.
use std::{collections::HashSet, sync::Arc, time::Duration};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use crate::auth::{UnifiedTokenClaims, validate_device_id};
use crate::error::{Result, ServerError};
use crate::infra::{ConnectionManager, SessionManager};
use crate::repository::casdoor_directory::CasdoorDirectory;

const PREFIX: &str = "casdoor:mobile:access:v1:";
const JTI_PREFIX: &str = "casdoor-redis:";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasdoorRedisConfig {
    pub url_env: String,
    pub organization: String,
    pub client_id: String,
    #[serde(default)]
    pub additional_client_ids: Vec<String>,
    #[serde(default = "default_interval")]
    pub recheck_interval_seconds: u64,
}
fn default_interval() -> u64 { 30 }
impl CasdoorRedisConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.url_env.is_empty() && !self.organization.is_empty() && !self.client_id.is_empty(), "incomplete account.casdoor_redis");
        let mut ids = HashSet::from([self.client_id.as_str()]);
        for id in &self.additional_client_ids {
            anyhow::ensure!(!id.is_empty() && id.trim() == id && ids.insert(id.as_str()),
                "invalid or duplicate additional Casdoor Client ID");
        }
        anyhow::ensure!((1..=300).contains(&self.recheck_interval_seconds), "Redis recheck interval must be 1..300 seconds");
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessRecord {
    user_id: String,
    organization: String,
    client_id: String,
    device_id: String,
    device_type: String,
    session_id: String,
    expires_at: i64,
}

impl AccessRecord {
    fn validate(&self, config: &CasdoorRedisConfig, now: i64) -> Result<()> {
        if self.organization != config.organization
            || (self.client_id != config.client_id
                && !config.additional_client_ids.contains(&self.client_id))
            || self.expires_at <= now || self.user_id.is_empty() || self.session_id.is_empty() {
            return Err(denied());
        }
        validate_device_id(&self.device_id)
    }
}

pub struct CasdoorRedisAuth {
    config: CasdoorRedisConfig,
    redis: Arc<crate::infra::redis::RedisClient>,
    pool: Arc<PgPool>,
    directory: Arc<CasdoorDirectory>,
}

fn denied() -> ServerError { ServerError::Unauthorized("Casdoor mobile session is invalid".into()) }
fn database(e: sqlx::Error) -> ServerError { ServerError::Database(e.to_string()) }

impl CasdoorRedisAuth {
    pub async fn new(config: CasdoorRedisConfig, pool: Arc<PgPool>, directory: Arc<CasdoorDirectory>) -> Result<Self> {
        config.validate().map_err(|e| ServerError::Validation(e.to_string()))?;
        let url = std::env::var(&config.url_env).map_err(|_| ServerError::Validation("Missing Casdoor auth Redis environment variable".into()))?;
        let redis_config = crate::config::RedisConfig {
            url, pool_size: 32, min_idle: 1, connection_timeout_secs: 5,
            command_timeout_ms: 3000, idle_timeout_secs: 300,
        };
        let redis = Arc::new(crate::infra::redis::RedisClient::new(&redis_config).await?);
        sqlx::query("SELECT session_key FROM public.privchat_casdoor_sessions LIMIT 0")
            .execute(pool.as_ref()).await.map_err(database)?;
        Ok(Self { config, redis, pool, directory })
    }

    async fn record(&self, hash: &str) -> Result<AccessRecord> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) { return Err(denied()); }
        let raw = self.redis.get(&format!("{PREFIX}{hash}")).await?
            .ok_or_else(denied)?;
        let record: AccessRecord = serde_json::from_str(&raw).map_err(|_| denied())?;
        record.validate(&self.config, Utc::now().timestamp())?;
        Ok(record)
    }

    pub async fn verify(&self, token: &str, expected_device: Option<&str>) -> Result<UnifiedTokenClaims> {
        if token.is_empty() || token.len() > 32768 { return Err(denied()); }
        let hash = hex::encode(Sha256::digest(token.as_bytes()));
        self.verify_hash(&hash, expected_device, true).await
    }

    async fn verify_hash(&self, hash: &str, expected_device: Option<&str>, allow_bind: bool) -> Result<UnifiedTokenClaims> {
        let record = self.record(hash).await?;
        if expected_device.is_some_and(|d| d != record.device_id) { return Err(denied()); }
        let user_id = self.directory.refresh_subject(&record.organization, &record.user_id).await
            .map_err(|e| ServerError::ServiceUnavailable(e.to_string()))?.ok_or_else(denied)?;
        if !self.directory.is_interactive(user_id).await.map_err(|e| ServerError::ServiceUnavailable(e.to_string()))? { return Err(denied()); }
        let version = self.bind(&record, user_id, allow_bind).await?;
        // Do not admit a record that expired or was revoked during database work.
        let latest = self.record(hash).await?;
        if latest.session_id != record.session_id || latest.user_id != record.user_id || latest.device_id != record.device_id { return Err(denied()); }
        Ok(UnifiedTokenClaims {
            iss: "casdoor-redis".into(), sub: user_id.to_string(), aud: vec![record.client_id],
            iat: Utc::now().timestamp(), exp: record.expires_at,
            jti: format!("{JTI_PREFIX}{hash}"), token_type: "access".into(),
            device_id: record.device_id, session_version: version,
            scope: vec!["user".into()], business_system_id: "casdoor-mobile".into(), app_id: record.device_type,
        })
    }

    async fn bind(&self, record: &AccessRecord, user_id: u64, allow_bind: bool) -> Result<i64> {
        let identity = serde_json::to_vec(&(&record.organization, &record.client_id, &record.session_id)).map_err(|_| denied())?;
        let key = hex::encode(Sha256::digest(identity));
        let device = uuid::Uuid::parse_str(&record.device_id).map_err(|_| denied())?;
        let mut tx = self.pool.begin().await.map_err(database)?;
        // Serialize first use across HTTP, IM and replicas, without renewing a local
        // device version on every request or on a Casdoor access-token refresh.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(format!("casdoor-device:{user_id}:{device}")).execute(&mut *tx).await.map_err(database)?;
        let binding: Option<(i64, uuid::Uuid, i64)> = sqlx::query_as(
            "SELECT user_id,device_id,session_version FROM public.privchat_casdoor_sessions WHERE session_key=$1")
            .bind(&key).fetch_optional(&mut *tx).await.map_err(database)?;
        let version = if let Some((bound_user, bound_device, version)) = binding {
            if bound_user != user_id as i64 || bound_device != device { return Err(denied()); }
            version
        } else {
            if !allow_bind { return Err(denied()); }
            let device_type = crate::auth::DeviceType::from_app_id(&record.device_type);
            let version: i64 = sqlx::query_scalar(
                "INSERT INTO public.privchat_devices (user_id,device_id,device_type,device_name,last_active_at)
                 VALUES ($1,$2,$3,'Casdoor mobile',$4)
                 ON CONFLICT (user_id,device_id) DO UPDATE SET
                    session_version=privchat_devices.session_version+1,
                    session_state=CASE WHEN privchat_devices.session_state IN (1,3) THEN 0 ELSE privchat_devices.session_state END,
                    kicked_at=CASE WHEN privchat_devices.session_state IN (1,3) THEN NULL ELSE privchat_devices.kicked_at END,
                    kicked_reason=CASE WHEN privchat_devices.session_state IN (1,3) THEN NULL ELSE privchat_devices.kicked_reason END,
                    kicked_by_device_id=CASE WHEN privchat_devices.session_state IN (1,3) THEN NULL ELSE privchat_devices.kicked_by_device_id END,
                    last_active_at=EXCLUDED.last_active_at
                 RETURNING session_version")
                .bind(user_id as i64).bind(device).bind(device_type.as_str()).bind(Utc::now().timestamp_millis())
                .fetch_one(&mut *tx).await.map_err(database)?;
            sqlx::query("INSERT INTO public.privchat_casdoor_sessions(session_key,user_id,device_id,session_version) VALUES ($1,$2,$3,$4)")
                .bind(&key).bind(user_id as i64).bind(device).bind(version).execute(&mut *tx).await.map_err(database)?;
            version
        };
        let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.privchat_devices WHERE user_id=$1 AND device_id=$2 AND session_version=$3 AND session_state=0)")
            .bind(user_id as i64).bind(device).bind(version).fetch_one(&mut *tx).await.map_err(database)?;
        if !active { return Err(denied()); }
        tx.commit().await.map_err(database)?;
        Ok(version)
    }

    pub fn start_rechecks(self: &Arc<Self>, sessions: Arc<SessionManager>, connections: Arc<ConnectionManager>) {
        let auth = self.clone();
        tokio::spawn(async move {
            use futures::{stream, StreamExt};
            let mut interval = tokio::time::interval(Duration::from_secs(auth.config.recheck_interval_seconds));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if auth.pool.is_closed() { return; }
                let snapshot = sessions.casdoor_sessions();
                stream::iter(snapshot).for_each_concurrent(32, |(id, old)| {
                    let auth = auth.clone(); let sessions = sessions.clone(); let connections = connections.clone();
                    async move {
                        let Some(hash) = old.jti.strip_prefix(JTI_PREFIX) else { return; };
                        let valid = matches!(auth.verify_hash(hash, Some(&old.device_id), false).await,
                            Ok(ref current) if current.sub == old.sub && current.session_version == old.session_version);
                        if !valid && sessions.unbind_if_token(&id, &old.jti) {
                            connections.force_close_session(id).await;
                        }
                    }
                }).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> CasdoorRedisConfig {
        CasdoorRedisConfig { url_env: "TEST_REDIS_URL".into(), organization: "org".into(), client_id: "app".into(), additional_client_ids: vec!["web-app".into()], recheck_interval_seconds: 30 }
    }

    fn record() -> AccessRecord {
        serde_json::from_value(serde_json::json!({
            "userId": "casdoor-string-id", "organization": "org", "clientId": "app",
            "deviceId": "550e8400-e29b-41d4-a716-446655440000", "deviceType": "android",
            "sessionId": "session-1", "expiresAt": 2000, "scope": "openid", "roles": [], "permissions": []
        })).unwrap()
    }

    #[test]
    fn accepts_casdoor_record_contract_before_expiry() {
        assert!(record().validate(&config(), 1999).is_ok());
    }

    #[test]
    fn expiry_boundary_and_device_format_are_checked() {
        assert!(record().validate(&config(), 2000).is_err());
        let mut value = record();
        value.device_id = "device-1".into();
        assert!(value.validate(&config(), 1999).is_err());
    }

    #[test]
    fn application_and_organization_must_match_configuration() {
        let mut value = record();
        value.organization = "another-org".into();
        assert!(value.validate(&config(), 1999).is_err());
        let mut value = record();
        value.client_id = "another-app".into();
        assert!(value.validate(&config(), 1999).is_err());
    }

    #[test]
    fn accepts_configured_website_client() {
        let mut value = record();
        value.client_id = "web-app".into();
        assert!(value.validate(&config(), 1999).is_ok());
    }

    #[test]
    fn recheck_interval_is_bounded() {
        assert!(config().validate().is_ok());
        let mut value = config();
        value.recheck_interval_seconds = 0;
        assert!(value.validate().is_err());
    }
}
