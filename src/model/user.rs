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

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Casdoor user domain object. Database names are native Casdoor names;
/// serde renames below preserve the existing public IM response contract only.
/// Credentials are intentionally absent: Casdoor alone manages passwords.
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    #[serde(rename = "id")]
    pub user_id: u64,
    pub owner: String,
    #[serde(rename = "casdoor_id")]
    pub id: String,
    #[serde(rename = "username")]
    pub name: Option<String>,
    pub phone: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    #[serde(rename = "avatar_url")]
    pub avatar: Option<String>,
    pub user_type: i16,
    pub is_forbidden: bool,
    pub is_deleted: bool,
    pub privacy_settings: Value,
    #[serde(rename = "created_at")]
    pub created_time: DateTime<Utc>,
    #[serde(rename = "updated_at")]
    pub updated_time: DateTime<Utc>,
    #[serde(rename = "last_active_at")]
    pub last_signin_time: Option<DateTime<Utc>>,
    pub business_system_id: Option<String>,
    pub sync_version: u64,
    pub qr_key: String,
}

/// Public IM profile response adapter. Storage and business code exclusively
/// use Casdoor fields; old response keys do not imply old database columns.
impl Serialize for User {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut response = serializer.serialize_map(Some(19))?;
        response.serialize_entry("id", &self.user_id)?;
        response.serialize_entry("owner", &self.owner)?;
        response.serialize_entry("casdoor_id", &self.id)?;
        response.serialize_entry("username", &self.name)?;
        response.serialize_entry("phone", &self.phone)?;
        response.serialize_entry("email", &self.email)?;
        response.serialize_entry("display_name", &self.display_name)?;
        response.serialize_entry("avatar_url", &self.avatar)?;
        response.serialize_entry("user_type", &self.user_type)?;
        response.serialize_entry("status", &self.status())?;
        response.serialize_entry("is_forbidden", &self.is_forbidden)?;
        response.serialize_entry("is_deleted", &self.is_deleted)?;
        response.serialize_entry("privacy_settings", &self.privacy_settings)?;
        response.serialize_entry("created_at", &self.created_time)?;
        response.serialize_entry("updated_at", &self.updated_time)?;
        response.serialize_entry("last_active_at", &self.last_signin_time)?;
        response.serialize_entry("business_system_id", &self.business_system_id)?;
        response.serialize_entry("sync_version", &self.sync_version)?;
        response.serialize_entry("qr_key", &self.qr_key)?;
        response.end()
    }
}

impl User {
    pub fn new(user_id: u64, name: String) -> Self {
        let now = Utc::now();
        Self {
            user_id,
            owner: "privchat".into(),
            id: uuid::Uuid::new_v4().to_string(),
            name: Some(name),
            phone: None,
            display_name: None,
            email: None,
            avatar: None,
            user_type: Self::infer_user_type(user_id),
            is_forbidden: false,
            is_deleted: false,
            privacy_settings: serde_json::json!({}),
            created_time: now,
            updated_time: now,
            last_signin_time: None,
            business_system_id: None,
            sync_version: 0,
            qr_key: uuid::Uuid::new_v4().to_string(),
        }
    }
    pub fn new_with_details(
        user_id: u64,
        name: String,
        display_name: Option<String>,
        email: Option<String>,
        avatar: Option<String>,
    ) -> Self {
        let mut user = Self::new(user_id, name);
        user.display_name = display_name;
        user.email = email;
        user.avatar = avatar;
        user
    }
    pub fn new_admin(
        user_id: u64,
        name: Option<String>,
        phone: Option<String>,
        email: Option<String>,
        display_name: Option<String>,
        avatar: Option<String>,
        user_type: i16,
        business_system_id: Option<String>,
    ) -> Self {
        let mut user = Self::new(
            user_id,
            name.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        );
        user.phone = phone;
        user.email = email;
        user.display_name = display_name;
        user.avatar = avatar;
        user.user_type = user_type;
        user.business_system_id = business_system_id;
        user
    }
    pub fn status(&self) -> UserStatus {
        if self.is_deleted {
            UserStatus::Deleted
        } else if self.is_forbidden {
            UserStatus::Suspended
        } else {
            UserStatus::Active
        }
    }
    pub fn set_status(&mut self, status: UserStatus) {
        self.is_deleted = status == UserStatus::Deleted;
        self.is_forbidden = status == UserStatus::Suspended;
        self.updated_time = Utc::now();
    }
    pub fn update_last_active(&mut self) {
        self.last_signin_time = Some(Utc::now());
        self.updated_time = Utc::now();
    }
    pub fn is_system_user(user_id: u64) -> bool {
        crate::config::is_system_user(user_id)
    }
    pub fn infer_user_type(user_id: u64) -> i16 {
        if Self::is_system_user(user_id) {
            1
        } else {
            0
        }
    }
    pub fn get_user_type_name(&self) -> &'static str {
        match self.user_type {
            0 => "普通用户",
            1 => "系统用户",
            2 => "机器人",
            3 => "私人助理",
            _ => "未知",
        }
    }
    pub fn is_bot(&self) -> bool {
        self.user_type == 2
    }
}

/// Wire status is derived from Casdoor flags; there is no status column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UserStatus {
    #[default]
    Active = 0,
    Suspended = 2,
    Deleted = 3,
}
impl UserStatus {
    pub fn from_i16(value: i16) -> Self {
        match value {
            2 => Self::Suspended,
            3 => Self::Deleted,
            _ => Self::Active,
        }
    }
    pub fn to_i16(self) -> i16 {
        self as i16
    }
}
#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn casdoor_flags_determine_status_and_preserve_type() {
        let mut user = User::new(2, "assistant".into());
        user.user_type = 3;
        assert_eq!(user.get_user_type_name(), "私人助理");
        user.is_forbidden = true;
        assert_eq!(user.status(), UserStatus::Suspended);
        user.is_deleted = true;
        assert_eq!(user.status(), UserStatus::Deleted);
        user.set_status(UserStatus::Active);
        assert!(!user.is_deleted && !user.is_forbidden);
    }

    #[test]
    fn response_adapter_preserves_numeric_im_id_without_credential_fields() {
        let user = User::new(123, "alice".into());
        let response = serde_json::to_value(&user).unwrap();
        assert_eq!(response["id"], 123);
        assert_eq!(response["casdoor_id"], user.id);
        assert_eq!(response["username"], "alice");
        assert!(response.get("password").is_none());
        assert!(response.get("password_hash").is_none());
        let restored: User = serde_json::from_value(response).unwrap();
        assert_eq!(restored.user_id, user.user_id);
        assert_eq!(restored.id, user.id);
        assert_eq!(restored.created_time, user.created_time);
    }
}

/// 设备信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// 设备ID
    pub device_id: String,
    /// 设备类型
    pub device_type: String,
    /// 应用版本
    pub app_version: String,
    /// 连接时间
    pub connected_at: DateTime<Utc>,
    /// 最后活动时间
    pub last_activity: DateTime<Utc>,
}

impl DeviceInfo {
    /// 创建新设备信息
    pub fn new(device_id: String, device_type: String, app_version: String) -> Self {
        let now = Utc::now();
        Self {
            device_id,
            device_type,
            app_version,
            connected_at: now,
            last_activity: now,
        }
    }

    /// 更新活动时间
    pub fn update_activity(&mut self) {
        self.last_activity = Utc::now();
    }
}

/// 用户会话（使用 msgtrans::SessionId）
#[derive(Debug, Clone)]
pub struct UserSession {
    /// 用户ID
    pub user_id: u64,
    /// 会话ID
    pub session_id: msgtrans::SessionId,
    /// 设备信息
    pub device_info: DeviceInfo,
    /// 连接时间
    pub connected_at: DateTime<Utc>,
    /// 最后心跳时间
    pub last_heartbeat: DateTime<Utc>,
    /// RPC 上下文
    pub rpc_context: crate::rpc::RpcContext,
}

impl UserSession {
    /// 创建新用户会话
    pub fn new(user_id: u64, session_id: msgtrans::SessionId, device_info: DeviceInfo) -> Self {
        let now = Utc::now();
        // 创建 RPC 上下文
        let rpc_context = crate::rpc::RpcContext::new()
            .with_user_id(user_id.to_string())
            .with_device_id(device_info.device_id.clone());

        Self {
            user_id,
            session_id,
            device_info,
            connected_at: now,
            last_heartbeat: now,
            rpc_context,
        }
    }

    /// 更新心跳时间
    pub fn update_heartbeat(&mut self) {
        self.last_heartbeat = Utc::now();
    }

    /// 检查会话是否过期
    pub fn is_expired(&self, timeout_secs: u64) -> bool {
        let now = Utc::now();
        let duration = now.signed_duration_since(self.last_heartbeat);
        duration.num_seconds() > timeout_secs as i64
    }
}
