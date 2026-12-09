//! External notification-card contract. Preserve the caller's JSON field names.
use serde::Deserialize;
use serde_json::Value;
use crate::error::ServerError;

pub const MAX_CARD_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendNotificationCardRequest {
    pub sender_id: u64,
    pub receiver_id: u64,
    pub metadata: Value,
    pub content: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Card {
    biz_type: String,
    source: Source,
    time: u64,
    image: String,
    title: String,
    description: String,
    items: Vec<Item>,
    routes: Vec<Route>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source { logo: String, name: String }

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item { name: String, value: String, route: Option<Route> }

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Route {
    name: String,
    color: String,
    route_type: Vec<Platform>,
    platform_routes: Vec<PlatformRoute>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
enum Platform { APP, PC, MINAPP, ADMIN }

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlatformRoute {
    #[serde(rename = "type")]
    platform: Platform,
    route: String,
}

impl SendNotificationCardRequest {
    pub fn normalize(&self) -> Result<(Value, String), ServerError> {
        if self.sender_id == 0 || self.receiver_id == 0
            || self.sender_id > i64::MAX as u64 || self.receiver_id > i64::MAX as u64
            || self.sender_id == self.receiver_id {
            return Err(invalid("sender_id/receiver_id must be distinct positive BIGINT IDs"));
        }
        let metadata = normalize_metadata(&self.metadata)?;
        let card: Card = serde_json::from_value(metadata.clone())
            .map_err(|e| invalid(&format!("invalid notification card: {e}")))?;
        let content = self.content.as_deref().filter(|s| !s.trim().is_empty())
            .or_else(|| (!card.title.trim().is_empty()).then_some(card.title.as_str()))
            .or_else(|| (!card.description.trim().is_empty()).then_some(card.description.as_str()))
            .unwrap_or("[通知]").to_string();
        if content.len() > 4096 { return Err(invalid("content exceeds 4096 UTF-8 bytes")); }
        Ok((metadata, content))
    }
}

fn invalid(message: &str) -> ServerError { ServerError::Validation(message.to_string()) }

pub fn normalize_metadata(value: &Value) -> Result<Value, ServerError> {
    let bytes = match value { Value::String(s) => s.len(), _ => value.to_string().len() };
    if bytes > MAX_CARD_BYTES { return Err(invalid("metadata exceeds 64 KiB")); }
    let value = match value {
        Value::String(s) => serde_json::from_str(s)
            .map_err(|_| invalid("metadata string must contain a JSON object"))?,
        value => value.clone(),
    };
    let card: Card = serde_json::from_value(value.clone())
        .map_err(|e| invalid(&format!("invalid notification card: {e}")))?;
    if card.biz_type != "notification_card" || card.time > i64::MAX as u64 {
        return Err(invalid("bizType must be notification_card; time must fit Unix milliseconds"));
    }
    // Validate without reserializing typed structs: the original card, including
    // caller-provided business time and platform spelling, is preserved verbatim.
    let _ = (&card.source.logo, &card.source.name, &card.image);
    for item in &card.items {
        let _ = (&item.name, &item.value);
        if let Some(route) = &item.route {
            validate_route(route)?;
        }
    }
    for route in &card.routes { validate_route(route)?; }
    Ok(value)
}

fn validate_route(route: &Route) -> Result<(), ServerError> {
    use std::collections::HashSet;
    let declared: HashSet<_> = route.route_type.iter().collect();
    let mut supplied = HashSet::new();
    let _ = (&route.name, &route.color);
    if declared.len() != route.route_type.len() {
        return Err(invalid("duplicate routeType platform"));
    }
    for target in &route.platform_routes {
        if !declared.contains(&target.platform) || !supplied.insert(&target.platform) {
            return Err(invalid("platformRoutes must have distinct types declared in routeType"));
        }
        if target.route.trim().is_empty() {
            return Err(invalid("platformRoutes.route must not be empty"));
        }
    }
    // Declaring four platforms with addresses for only APP/PC is supported.
    Ok(())
}

/// The current wire transport sends NewMessage as a JSON envelope. Its typed
/// System metadata is empty, so preserve this explicit business payload in the
/// durable legacy projection and restore it when preparing JSON delivery.
pub(crate) fn attach_card(metadata: &Value, envelope: &mut Value) {
    if metadata.get("bizType").and_then(Value::as_str) == Some("notification_card") {
        if let Some(object) = envelope.as_object_mut() {
            object.insert("metadata".into(), metadata.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({"bizType":"notification_card","source":{"logo":"","name":"党务活动"},
            "time":154562646656_u64,"image":"","title":"活动通知","description":"",
            "items":[{"name":"交易对象","value":"余额宝","route":{
                "name":"去领取","color":"#fff","routeType":["APP","PC","MINAPP","ADMIN"],
                "platformRoutes":[{"type":"APP","route":"app://activity/1"},{"type":"PC","route":"https://example.com/1"}]}}],
            "routes":[]})
    }

    #[test]
    fn preserves_exact_object_and_accepts_string_form() {
        let value = sample();
        assert_eq!(normalize_metadata(&value).unwrap(), value);
        assert_eq!(normalize_metadata(&Value::String(value.to_string())).unwrap(), value);
        let request = SendNotificationCardRequest { sender_id:1, receiver_id:2, metadata:value, content:None };
        assert_eq!(request.normalize().unwrap().1, "活动通知");
    }

    #[test]
    fn item_routes_are_optional_but_validated_when_present() {
        let mut value = sample();
        let with_route = value["items"][0].clone();
        value["items"] = json!([
            {"name":"快递公司","value":"韵达快递"},
            {"name":"快递单号","value":"435475790543147","route":null},
            with_route
        ]);
        assert_eq!(normalize_metadata(&value).unwrap(), value);
        assert_eq!(normalize_metadata(&Value::String(value.to_string())).unwrap(), value);
        for invalid_route in [json!({}), json!(""), json!(false)] {
            value["items"][0]["route"] = invalid_route;
            assert!(normalize_metadata(&value).is_err());
        }
    }

    #[test]
    fn rejects_wrong_contract_and_duplicate_platforms() {
        let mut value = sample();
        value["biz_type"] = json!("notification_card");
        assert!(normalize_metadata(&value).is_err());
        let mut value = sample();
        value["items"][0]["route"]["platformRoutes"][1]["type"] = json!("APP");
        assert!(normalize_metadata(&value).is_err());
        assert!(normalize_metadata(&json!("[]")).is_err());
        assert!(normalize_metadata(&json!("x".repeat(MAX_CARD_BYTES + 1))).is_err());
    }

    #[test]
    fn card_survives_legacy_envelope_projection() {
        let mut envelope = json!({"content":"摘要","metadata":null});
        attach_card(&sample(), &mut envelope);
        assert_eq!(envelope["metadata"], sample());
        assert_eq!(envelope["content"], "摘要");
    }
}
