// Copyright 2024 Shanghai Boyu Information Technology Co., Ltd.
// https://privchat.dev
//
// Author: zoujiaqing <zoujiaqing@gmail.com>
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use crate::auth::UnifiedTokenClaims;
use chrono::{DateTime, Duration, Utc};
use dashmap::DashMap;
use msgtrans::SessionId;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// 会话信息
#[derive(Clone, Debug)]
pub struct SessionInfo {
    /// 用户 ID
    pub user_id: String,
    /// 设备 ID
    pub device_id: String,
    /// 认证时间
    pub authenticated_at: DateTime<Utc>,
    /// 最后活跃时间
    pub last_active_at: DateTime<Utc>,
    /// JWT 声明
    pub jwt_claims: UnifiedTokenClaims,
    /// 客户端 pts（服务器维护，推送离线消息后更新）
    pub client_pts: u64,
    /// 是否已准备好接收补差和实时推送
    pub ready_for_push: bool,
}

/// 会话管理器
///
/// 负责管理 session_id 与 user_id 的映射关系，
/// 用于后续请求的认证和授权
#[derive(Clone)]
pub struct SessionManager {
    /// 会话映射：session_id -> SessionInfo
    sessions: Arc<DashMap<SessionId, SessionInfo>>,
    directory_available: Arc<AtomicBool>,
    external_directory_available: Arc<AtomicBool>,
    /// 会话超时时间
    session_timeout: Duration,
}

impl SessionManager {
    pub fn casdoor_sessions(&self) -> Vec<(SessionId, UnifiedTokenClaims)> {
        self.sessions.iter().filter(|entry| entry.jwt_claims.jti.starts_with("casdoor-redis:"))
            .map(|entry| (entry.key().clone(), entry.jwt_claims.clone())).collect()
    }

    pub fn unbind_if_token(&self, id: &SessionId, jti: &str) -> bool {
        self.sessions.remove_if(id, |_, info| info.jwt_claims.jti == jti).is_some()
    }

    /// 创建新的会话管理器
    ///
    /// # 参数
    /// - session_timeout_hours: 会话超时时间（小时）
    pub fn new(session_timeout_hours: i64) -> Self {
        Self {
            sessions: Arc::new(DashMap::new()),
            directory_available: Arc::new(AtomicBool::new(true)),
            external_directory_available: Arc::new(AtomicBool::new(true)),
            session_timeout: Duration::hours(session_timeout_hours),
        }
    }

    /// 绑定会话
    ///
    /// 在用户成功认证后调用，建立 session_id 与 user_id 的映射
    pub async fn bind_session(
        &self,
        session_id: SessionId,
        user_id: String,
        device_id: String,
        jwt_claims: UnifiedTokenClaims,
    ) {
        let info = SessionInfo {
            user_id: user_id.clone(),
            device_id: device_id.clone(),
            authenticated_at: Utc::now(),
            last_active_at: Utc::now(),
            jwt_claims,
            client_pts: 0,         // 初始化为 0，推送离线消息后更新
            ready_for_push: false, // AUTH 后默认未 READY
        };

        self.sessions.insert(session_id.clone(), info);

        tracing::info!(
            "✅ 会话绑定成功: session={}, user={}, device={}, client_pts=0",
            session_id,
            user_id,
            device_id
        );
    }

    /// 更新客户端的 client_pts（推送离线消息后调用）
    pub async fn update_client_pts(&self, session_id: &SessionId, client_pts: u64) {
        if let Some(mut info) = self.sessions.get_mut(session_id) {
            info.client_pts = client_pts;
            info.last_active_at = Utc::now();
        }
    }

    /// 获取客户端的 client_pts
    pub async fn get_client_pts(&self, session_id: &SessionId) -> Option<u64> {
        self.sessions.get(session_id).map(|info| info.client_pts)
    }

    /// 标记会话已 READY（幂等）
    ///
    /// 返回值:
    /// - true: 首次从 not-ready 转为 ready
    /// - false: 原本已经 ready 或 session 不存在
    pub async fn mark_ready_for_push(&self, session_id: &SessionId) -> bool {
        if let Some(mut info) = self.sessions.get_mut(session_id) {
            let transitioned = !info.ready_for_push;
            info.ready_for_push = true;
            info.last_active_at = Utc::now();
            transitioned
        } else {
            false
        }
    }

    /// 检查会话是否已 READY
    pub async fn is_ready_for_push(&self, session_id: &SessionId) -> bool {
        if !self.directory_available.load(Ordering::Acquire) || !self.external_directory_available.load(Ordering::Acquire) {
            return false;
        }
        self.sessions
            .get(session_id)
            .map(|info| info.ready_for_push && info.jwt_claims.exp > Utc::now().timestamp())
            .unwrap_or(false)
    }

    /// 获取用户 ID
    ///
    /// 根据 session_id 查询对应的 user_id
    ///
    /// # 返回
    /// - Some(user_id) - 会话已认证
    /// - None - 会话未认证或不存在
    pub async fn get_user_id(&self, session_id: &SessionId) -> Option<String> {
        if !self.directory_available.load(Ordering::Acquire) || !self.external_directory_available.load(Ordering::Acquire) {
            return None;
        }
        self.sessions
            .get(session_id)
            .filter(|info| info.jwt_claims.exp > Utc::now().timestamp())
            .map(|info| info.user_id.clone())
    }

    /// 获取完整会话信息
    pub async fn get_session_info(&self, session_id: &SessionId) -> Option<SessionInfo> {
        if !self.directory_available.load(Ordering::Acquire) || !self.external_directory_available.load(Ordering::Acquire) {
            return None;
        }
        self.sessions
            .get(session_id)
            .filter(|info| info.jwt_claims.exp > Utc::now().timestamp())
            .map(|entry| entry.value().clone())
    }

    /// 更新活跃时间
    ///
    /// 在每次请求时调用，用于会话保活
    pub async fn update_active_time(&self, session_id: &SessionId) {
        if let Some(mut info) = self.sessions.get_mut(session_id) {
            info.last_active_at = Utc::now();
        }
    }

    /// 解绑会话
    ///
    /// 在用户断开连接或登出时调用
    pub async fn unbind_session(&self, session_id: &SessionId) {
        if let Some((_, info)) = self.sessions.remove(session_id) {
            tracing::info!(
                "🔓 会话解绑: session={}, user={}, device={}",
                session_id,
                info.user_id,
                info.device_id
            );
        }
    }

    /// 清理过期会话
    ///
    /// 定期调用，清理长时间未活跃的会话
    pub async fn cleanup_expired_sessions(&self) -> usize {
        let now = Utc::now();
        let mut cleaned = 0;
        self.sessions.retain(|session_id, info| {
            let elapsed = now.signed_duration_since(info.last_active_at);
            let expired = elapsed > self.session_timeout || info.jwt_claims.exp <= now.timestamp();

            if expired {
                cleaned += 1;
                tracing::info!(
                    "🧹 清理过期会话: session={}, user={}, inactive_for={}h",
                    session_id,
                    info.user_id,
                    elapsed.num_hours()
                );
            }

            !expired
        });

        if cleaned > 0 {
            tracing::info!("🧹 会话清理完成: 清理了 {} 个过期会话", cleaned);
        }

        cleaned
    }

    /// 列出用户的所有会话
    ///
    /// 用于设备管理，查看用户在哪些设备上登录
    pub async fn list_user_sessions(&self, user_id: u64) -> Vec<(SessionId, SessionInfo)> {
        self.sessions
            .iter()
            .filter(|entry| {
                let info = entry.value();
                info.user_id
                    .parse::<u64>()
                    .map(|id| id == user_id)
                    .unwrap_or(false)
            })
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect()
    }

    /// 获取会话总数
    pub async fn clear_all_sessions(&self) {
        self.sessions.clear();
    }

    pub fn set_directory_available(&self, available: bool) {
        self.directory_available.store(available, Ordering::Release);
    }

    pub fn set_external_directory_available(&self, available: bool) {
        self.external_directory_available.store(available, Ordering::Release);
    }

    pub async fn session_count(&self) -> usize {
        self.sessions.len()
    }

    /// 获取在线用户数
    pub async fn online_user_count(&self) -> usize {
        let mut users = std::collections::HashSet::new();
        for info in self.sessions.iter() {
            users.insert(info.user_id.clone());
        }
        users.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::UnifiedTokenClaims;

    #[tokio::test]
    async fn local_listener_recovery_cannot_override_remote_directory_failure() {
        let manager=SessionManager::new(24);
        let id=SessionId::new(97);
        manager.bind_session(id.clone(),"1001".into(),"device".into(),create_test_claims(1001,"device")).await;
        manager.set_external_directory_available(false);
        manager.set_directory_available(false);
        manager.set_directory_available(true);
        assert!(manager.get_user_id(&id).await.is_none());
        assert!(manager.get_session_info(&id).await.is_none());
        assert!(!manager.is_ready_for_push(&id).await);
    }

    #[tokio::test]
    async fn expired_tokens_cannot_keep_a_session_authorized_or_ready() {
        let manager = SessionManager::new(24);
        let id = SessionId::new(99);
        let mut claims = create_test_claims(1001, "device-1");
        claims.exp = Utc::now().timestamp() - 1;
        manager
            .bind_session(id.clone(), "1001".into(), "device-1".into(), claims)
            .await;
        manager.mark_ready_for_push(&id).await;
        manager.update_active_time(&id).await;
        assert!(manager.get_user_id(&id).await.is_none());
        assert!(manager.get_session_info(&id).await.is_none());
        assert!(!manager.is_ready_for_push(&id).await);
        assert_eq!(manager.cleanup_expired_sessions().await, 1);
    }

    #[tokio::test]
    async fn directory_outage_denies_bound_sessions_until_they_reauthenticate() {
        let manager = SessionManager::new(24);
        let id = SessionId::new(98);
        manager
            .bind_session(
                id.clone(),
                "1001".into(),
                "device".into(),
                create_test_claims(1001, "device"),
            )
            .await;
        manager.mark_ready_for_push(&id).await;
        manager.set_directory_available(false);
        assert!(manager.get_user_id(&id).await.is_none());
        assert!(manager.get_session_info(&id).await.is_none());
        assert!(!manager.is_ready_for_push(&id).await);
        manager.clear_all_sessions().await;
        manager.set_directory_available(true);
        assert!(manager.get_session_info(&id).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_session_updates_keep_their_own_state() {
        let manager = SessionManager::new(24);
        let mut tasks = tokio::task::JoinSet::new();
        for i in 1..=256 {
            let manager = manager.clone();
            tasks.spawn(async move {
                let id = SessionId::new(i);
                manager
                    .bind_session(
                        id.clone(),
                        i.to_string(),
                        "device".into(),
                        create_test_claims(i as u64, "device"),
                    )
                    .await;
                for pts in 1..=32 {
                    manager.update_client_pts(&id, pts).await;
                    manager.update_active_time(&id).await;
                    assert_eq!(manager.get_user_id(&id).await, Some(i.to_string()));
                }
                assert_eq!(manager.get_client_pts(&id).await, Some(32));
                assert!(manager.mark_ready_for_push(&id).await);
                assert!(!manager.mark_ready_for_push(&id).await);
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        assert_eq!(manager.session_count().await, 256);
        assert_eq!(manager.online_user_count().await, 256);
        manager.clear_all_sessions().await;
        assert_eq!(manager.session_count().await, 0);
    }

    fn create_test_claims(user_id: u64, device_id: &str) -> UnifiedTokenClaims {
        UnifiedTokenClaims {
            sub: user_id.to_string(),
            device_id: device_id.to_string(),
            exp: (Utc::now() + Duration::hours(24)).timestamp(),
            iat: Utc::now().timestamp(),
            jti: uuid::Uuid::new_v4().to_string(),
            iss: "test".to_string(),
            aud: vec!["test".to_string()],
            business_system_id: "test-business".to_string(),
            app_id: "test-app".to_string(),
            session_version: 1,
            token_type: "access".to_string(),
            scope: vec!["im".to_string()],
        }
    }

    #[tokio::test]
    async fn test_bind_and_get_session() {
        let manager = SessionManager::new(24);
        let session_id = SessionId::new(1);
        let claims = create_test_claims(1001, "device-1");

        // 绑定会话
        manager
            .bind_session(
                session_id.clone(),
                "1001".to_string(),
                "device-1".to_string(),
                claims,
            )
            .await;

        // 获取用户 ID
        let user_id = manager.get_user_id(&session_id).await;
        assert_eq!(user_id, Some("1001".to_string()));
    }

    #[tokio::test]
    async fn test_unbind_session() {
        let manager = SessionManager::new(24);
        let session_id = SessionId::new(1);
        let claims = create_test_claims(1001, "device-1");

        manager
            .bind_session(
                session_id.clone(),
                "1001".to_string(),
                "device-1".to_string(),
                claims,
            )
            .await;

        // 解绑会话
        manager.unbind_session(&session_id).await;

        // 验证已解绑
        let user_id = manager.get_user_id(&session_id).await;
        assert_eq!(user_id, None);
    }

    #[tokio::test]
    async fn test_list_user_sessions() {
        let manager = SessionManager::new(24);
        let claims = create_test_claims(1001, "device-1");

        // 同一用户的多个会话
        manager
            .bind_session(
                SessionId::new(1),
                "1001".to_string(),
                "device-1".to_string(),
                claims.clone(),
            )
            .await;

        manager
            .bind_session(
                SessionId::new(2),
                "1001".to_string(),
                "device-2".to_string(),
                claims.clone(),
            )
            .await;

        // 列出用户的所有会话
        let sessions = manager.list_user_sessions(1001).await;
        assert_eq!(sessions.len(), 2);
    }
}
