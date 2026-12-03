//! Commit-time database notifications invalidate every IM node's local profile
//! cache. On a notification gap, clear bindings so missed account bans cannot
//! leave authenticated sessions running indefinitely.

use crate::infra::{CacheManager, ConnectionManager, SessionManager};
use sqlx::{postgres::PgListener, PgPool};
use std::{sync::Arc, time::Duration};

/// Durable cross-database outbox worker. The local LISTEN worker remains
/// responsible for cache eviction and closing connections on every IM node.
pub fn start_remote(
    directory: Arc<crate::repository::casdoor_directory::CasdoorDirectory>,
    sessions: Arc<SessionManager>,
) {
    tokio::spawn(async move {
        let mut unavailable=false;
        loop {
            match tokio::time::timeout(Duration::from_secs(30),directory.drain_once()).await {
                Ok(Ok(count)) => {
                    if count>0 {continue;} // Catch up before allowing sessions again.
                    if unavailable {
                        sessions.clear_all_sessions().await;
                        sessions.set_external_directory_available(true);
                        unavailable=false;
                    }
                }
                _ => {
                    sessions.set_external_directory_available(false);
                    sessions.clear_all_sessions().await;
                    if !unavailable {tracing::warn!("Casdoor outbox unavailable; IM sessions require reconnect");}
                    unavailable=true;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

pub async fn start(
    pool: &PgPool,
    cache: Arc<CacheManager>,
    connections: Arc<ConnectionManager>,
    sessions: Arc<SessionManager>,
) -> Result<(), sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen("privchat_user_changed").await?;
    listener.eager_reconnect(false);
    let pool = pool.clone();
    tokio::spawn(async move {
        loop {
            match listener.try_recv().await {
                Ok(Some(notification)) => {
                    let Ok(user_id) = notification.payload().parse::<u64>() else {
                        continue;
                    };
                    if let Err(error) = cache.invalidate_user_profile(user_id).await {
                        tracing::warn!(%error, user_id, "Casdoor profile cache invalidation failed");
                    }
                    let active: Result<bool, _> = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM \"user\" WHERE user_id=$1 AND (NOT COALESCE(is_forbidden,false) AND NOT COALESCE(is_deleted,false)))")
                        .bind(user_id as i64).fetch_one(&pool).await;
                    for connection in connections.get_user_connections(user_id).await {
                        let version = sessions
                            .get_session_info(&connection.session_id)
                            .await
                            .map(|session| session.jwt_claims.session_version);
                        let valid: Result<bool, _> = sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM privchat_devices WHERE user_id=$1
                             AND device_id::text=$2 AND session_state=0 AND session_version=$3)",
                        )
                        .bind(user_id as i64)
                        .bind(&connection.device_id)
                        .bind(version)
                        .fetch_one(&pool)
                        .await;
                        if !matches!(active, Ok(true)) || !matches!(valid, Ok(true)) {
                            sessions.unbind_session(&connection.session_id).await;
                            connections.force_close_session(connection.session_id).await;
                        }
                    }
                }
                Ok(None) | Err(_) => {
                    // PostgreSQL NOTIFY is not a durable event log. A reconnect
                    // must not silently retain pre-gap authorization or profiles.
                    sessions.set_directory_available(false);
                    sessions.clear_all_sessions().await;
                    cache.invalidate_all_local_user_profiles();
                    tracing::warn!(
                        "Casdoor directory notification gap: IM sessions require reconnect"
                    );
                    loop {
                        if pool.is_closed() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        let replacement = async {
                            let mut next = PgListener::connect_with(&pool).await?;
                            next.listen("privchat_user_changed").await?;
                            next.eager_reconnect(false);
                            Ok::<_, sqlx::Error>(next)
                        }
                        .await;
                        if let Ok(next) = replacement {
                            listener = next;
                            sessions.clear_all_sessions().await;
                            sessions.set_directory_available(true);
                            break;
                        }
                    }
                }
            }
        }
    });
    Ok(())
}
