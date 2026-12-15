//! JPush REST v3 notification provider (Registration ID targeting).
use async_trait::async_trait;
use serde_json::{json, Value};
use crate::config::PushJpushConfig;
use crate::error::{Result, ServerError};
use crate::push::types::{locale::PushLocale, PushTask, PushVendor};
use super::PushProvider;

pub struct JpushProvider {
    client: reqwest::Client,
    config: PushJpushConfig,
}

impl JpushProvider {
    pub fn new(config: PushJpushConfig) -> Result<Self> {
        if config.app_key.as_deref().is_none_or(|s| s.trim().is_empty())
            || config.master_secret.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err(ServerError::Validation("JPush enabled but AppKey/MasterSecret missing".into()));
        }
        if config.time_to_live > 864000 {
            return Err(ServerError::Validation("JPush time_to_live must be 0..864000 seconds".into()));
        }
        Ok(Self { client: super::build_http_client(), config })
    }

    fn payload(&self, task: &PushTask) -> Value {
        let (title, body) = task.payload.notification_text(PushLocale::parse(task.locale.as_deref()));
        // Keep business bodies and credentials out of extras; IDs are strings
        // to avoid JavaScript integer precision loss on notification click.
        let extras = json!({
            "type": task.payload.r#type,
            "channel_id": task.payload.conversation_id.to_string(),
            "channel_type": task.payload.channel_type,
            "message_id": task.payload.message_id.to_string(),
            "sender_id": task.payload.sender_id.to_string()
        });
        let mut android = json!({"alert":body, "title":title, "extras":extras});
        if !task.push_sound { android["alert_type"] = json!(0); }
        if let Some(channel) = self.config.android_channel_id.as_deref().filter(|s| !s.is_empty()) {
            android["channel_id"] = json!(channel);
        }
        let mut ios = json!({"alert":{"title":title,"body":body}, "extras":extras});
        if task.push_sound { ios["sound"] = json!("default"); }
        else { ios["sound"] = json!(""); }
        if task.payload.unread_total > 0 { ios["badge"] = json!(task.payload.unread_total); }
        json!({
            "platform":["android","ios"],
            "audience":{"registration_id":[task.push_token]},
            "notification":{"android":android,"ios":ios},
            "options":{"time_to_live":self.config.time_to_live,
                "apns_production":self.config.apns_production}
        })
    }

    fn response_error(status: u16, code: Option<i64>) -> ServerError {
        let message = format!("JPush rejected push: HTTP {status}, code={code:?}");
        // 1011 also means wrong AppKey or an audience mismatch; do not erase a
        // valid device Registration ID based on this ambiguous response.
        if status == 429 || status >= 500 {
            ServerError::ServiceUnavailable(message)
        } else {
            ServerError::Validation(message)
        }
    }
}

#[async_trait]
impl PushProvider for JpushProvider {
    async fn send(&self, task: &PushTask) -> Result<()> {
        if task.push_token.trim().is_empty() {
            return Err(ServerError::Validation("JPush Registration ID is empty".into()));
        }
        let response = self.client.post("https://api.jpush.cn/v3/push")
            .basic_auth(self.config.app_key.as_deref().unwrap_or_default(), self.config.master_secret.as_deref())
            .json(&self.payload(task)).send().await
            .map_err(|_| ServerError::ServiceUnavailable("JPush HTTP request failed".into()))?;
        let status = response.status().as_u16();
        let body: Value = response.json().await.map_err(|_| {
            if status == 200 {
                ServerError::ServiceUnavailable("JPush invalid success response".into())
            } else { Self::response_error(status, None) }
        })?;
        if status == 200 && body.get("msg_id").is_some() && body.get("error").is_none() {
            tracing::info!(task_id=%task.task_id, msg_id=%body["msg_id"], "JPush accepted notification");
            Ok(())
        } else {
            Err(Self::response_error(status, body["error"]["code"].as_i64()))
        }
    }
    fn vendor(&self) -> PushVendor { PushVendor::Jpush }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::push::types::PushPayload;
    #[test]
    fn notification_targets_registration_and_respects_privacy() {
        let provider = JpushProvider::new(PushJpushConfig {
            app_key: Some("test-key".into()), master_secret: Some("test-secret".into()),
            ..Default::default()
        }).unwrap();
        let mut task = PushTask {
            task_id:"task".into(), intent_id:"intent".into(), user_id:1,
            device_id:"device".into(), vendor:PushVendor::Jpush, push_token:"registration".into(),
            locale:Some("zh-CN".into()), push_sound:false,
            payload: PushPayload {
                sender_name: Some("通知助手".into()),
                r#type:"new_message".into(), conversation_id:9007199254740993,
                channel_type:1, unread_total:2, message_type:"text".into(),
                show_preview:false, message_id:2, sender_id:3, content_preview:"private body".into()
            }
        };
        let payload = provider.payload(&task);
        assert_eq!(payload["audience"]["registration_id"][0], "registration");
        assert_eq!(payload["notification"]["ios"]["badge"], 2);
        assert_eq!(payload["notification"]["android"]["extras"]["channel_id"], "9007199254740993");
        assert!(!payload.to_string().contains("private body"));
        assert!(!payload.to_string().contains("通知助手"));
        assert!(!payload.to_string().contains("test-secret"));
        assert!(payload.get("message").is_none()); // OS notification, not app-only data
        let card = json!({"bizType":"notification_card", "title":"快递已发货",
            "description":"您的包裹已交由韵达配送", "routes":[{"route":"private-route"}]});
        for metadata in [card.clone(), json!(card.to_string())] {
            let (kind, preview) = crate::push::types::message_notification_preview(
                "system", &json!({"content":"[通知]", "metadata":metadata}),
            );
            task.payload.message_type = kind;
            task.payload.content_preview = preview;
            task.payload.show_preview = true;
            let visible = provider.payload(&task);
            assert_eq!(visible["notification"]["android"]["title"], "通知助手");
            assert_eq!(visible["notification"]["android"]["alert"], "快递已发货：您的包裹已交由韵达配送");
            assert_eq!(visible["notification"]["ios"]["alert"]["title"], "通知助手");
            assert_eq!(visible["notification"]["ios"]["alert"]["body"], visible["notification"]["android"]["alert"]);
            assert!(!visible.to_string().contains("private-route"));
            task.payload.show_preview = false;
            let hidden = provider.payload(&task).to_string();
            assert!(!hidden.contains("快递已发货"));
            assert!(!hidden.contains("通知助手"));
        }
    }
    #[test]
    fn configuration_and_error_classification() {
        assert!(JpushProvider::new(PushJpushConfig::default()).is_err());
        assert!(matches!(JpushProvider::response_error(429, None), ServerError::ServiceUnavailable(_)));
        assert!(matches!(JpushProvider::response_error(400, Some(1011)), ServerError::Validation(_)));
    }
}
