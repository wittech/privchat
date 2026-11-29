//! Requires PRIVCHAT_TEST_DATABASE_URL pointing at a disposable PostgreSQL server.
mod common;

use privchat::{
    auth::{
        DeviceInfo, DeviceManagerDb, IssueParams, SessionVerifyResult, TokenService,
        UnifiedTokenService,
    },
    config::JwtConfig,
    model::user::{User, UserStatus},
    repository::{RefreshTokenRepository, UserRepository},
};
use sqlx::{postgres::PgListener, Executor};
use std::sync::Arc;

#[tokio::test]
async fn cutover_preserves_repository_contract_and_revokes_devices_atomically() {
    let db = common::ScratchDatabase::create("casdoor")
        .await
        .expect("Set PRIVCHAT_TEST_DATABASE_URL; this test must not silently skip");
    let mut conn = db.connect().await;
    privchat::migrate::apply_pending(&mut conn, |_| {})
        .await
        .unwrap();
    conn.execute(
        r#"
        CREATE SCHEMA casdoor;
        CREATE TABLE casdoor."user" (
            owner text,name text,id text,password text,password_type text,password_salt text,
            phone text,email text,display_name text,avatar text,
            is_forbidden bool DEFAULT false,is_deleted bool DEFAULT false,
            created_time text DEFAULT '2026-11-29T08:00:00+08:00',updated_time text DEFAULT '',
            last_signin_time text DEFAULT '',PRIMARY KEY(owner,name));
        INSERT INTO casdoor."user"(owner,name,id,password,display_name,avatar)
        VALUES('org','alice','stable-sub','never-expose-this-password','Alice','alice.png');
        INSERT INTO public.privchat_users(user_id,username,qr_key) VALUES(101,'alice','old-key');
    "#,
    )
    .await
    .unwrap();
    sqlx::query("CALL public.privchat_merge_casdoor_users('casdoor.\"user\"'::regclass,$1::jsonb)")
        .bind(serde_json::json!([{"user_id":101,"owner":"org","name":"alice"}]))
        .execute(&mut conn)
        .await
        .unwrap();
    let database = privchat::infra::Database::new_with_user_table(
        &db.url(),
        &Default::default(),
        "casdoor.user",
    )
    .await
    .unwrap();
    let pool = Arc::new(database.pool().clone());
    assert!(sqlx::query_scalar::<_, Option<String>>(
        "SELECT to_regclass('public.privchat_users')::text"
    )
    .fetch_one(pool.as_ref())
    .await
    .unwrap()
    .is_none());
    let users = UserRepository::new(pool.clone()).with_external_identity(true);
    let mut alice = users.find_by_id(101).await.unwrap().unwrap();
    assert_eq!(alice.name.as_deref(), Some("alice"));
    assert_eq!(alice.avatar.as_deref(), Some("alice.png"));
    assert_eq!(alice.created_time.timestamp_millis(), 1_795_910_400_000);
    assert!(serde_json::to_value(&alice)
        .unwrap()
        .get("password")
        .is_none());
    assert!(matches!(
        users.create(&User::new(0, "forbidden".into())).await,
        Err(privchat::error::ServerError::Forbidden(_))
    ));
    alice.display_name = Some("Updated Alice".into());
    alice.privacy_settings = serde_json::json!({"allow_search":false});
    users.update(&alice).await.unwrap();
    let (display, privacy, password): (String, serde_json::Value, String) = sqlx::query_as(
        "SELECT display_name,privacy_settings,password FROM casdoor.\"user\" WHERE user_id=101",
    )
    .fetch_one(pool.as_ref())
    .await
    .unwrap();
    assert_eq!(display, "Updated Alice");
    assert_eq!(privacy["allow_search"], false);
    assert_eq!(password, "never-expose-this-password");
    // Direct-channel code locks the physical Casdoor row.
    let mut tx = pool.begin().await.unwrap();
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT user_id FROM \"user\" WHERE user_id=101 FOR UPDATE")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(ids, vec![101]);
    tx.commit().await.unwrap();
    assert_eq!(
        users
            .find_all_paginated(0, u32::MAX, None)
            .await
            .unwrap()
            .0
            .len(),
        1
    );

    let rsa = Arc::new(
        TokenService::from_config(JwtConfig {
            algorithm: privchat::config::JwtAlgorithm::Hs256,
            secret: "temporary-test-secret-at-least-32-chars".into(),
            issuer: "test".into(),
            default_audience: vec!["im".into()],
            access_ttl_secs: 3600,
            refresh_ttl_secs: 86400,
            ..Default::default()
        })
        .unwrap(),
    );
    let devices = Arc::new(DeviceManagerDb::new(pool.clone()));
    let refresh = Arc::new(RefreshTokenRepository::new(pool.clone()));
    let svc = UnifiedTokenService::new(
        rsa,
        devices.clone(),
        refresh,
        vec!["im".into()],
        "test".into(),
        3600,
        86400,
    );
    let params = IssueParams {
        user_id: 101,
        device_id: Some("550e8400-e29b-41d4-a716-446655440000".into()),
        device_info: DeviceInfo {
            app_id: "web".into(),
            device_name: "test".into(),
            device_model: "test".into(),
            os_version: "1".into(),
            app_version: "1".into(),
        },
        scope: None,
        audience: None,
        business_system_id: None,
        access_ttl_secs: None,
        ip_address: "127.0.0.1".into(),
    };
    let issued = svc.issue(params.clone()).await.unwrap();
    assert!(matches!(
        devices
            .verify_device_session(101, &issued.device_id, issued.session_version)
            .await
            .unwrap(),
        SessionVerifyResult::Valid { .. }
    ));
    assert!(matches!(
        devices
            .verify_device_session(101, &issued.device_id, issued.session_version + 1)
            .await
            .unwrap(),
        SessionVerifyResult::VersionMismatch { .. }
    ));

    let mut listener = PgListener::connect(&db.url()).await.unwrap();
    listener.listen("privchat_user_changed").await.unwrap();
    sqlx::query("UPDATE casdoor.\"user\" SET is_forbidden=true WHERE user_id=101")
        .execute(pool.as_ref())
        .await
        .unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(3), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.payload(), "101");
    assert_eq!(
        users.find_by_id(101).await.unwrap().unwrap().status(),
        UserStatus::Suspended
    );
    assert!(svc
        .refresh(&issued.refresh_token, &issued.device_id)
        .await
        .is_err());
    assert!(svc.issue(params.clone()).await.is_err());
    assert!(!svc.introspect(&issued.access_token).await.active);
    sqlx::query("UPDATE casdoor.\"user\" SET is_forbidden=false WHERE user_id=101")
        .execute(pool.as_ref())
        .await
        .unwrap();
    assert!(!svc.introspect(&issued.access_token).await.active);
    let renewed = svc.issue(params).await.unwrap();
    assert!(svc.introspect(&renewed.access_token).await.active);
    sqlx::query("UPDATE casdoor.\"user\" SET password='changed-in-casdoor' WHERE user_id=101")
        .execute(pool.as_ref())
        .await
        .unwrap();
    assert!(!svc.introspect(&renewed.access_token).await.active);
    assert!(svc
        .refresh(&renewed.refresh_token, &renewed.device_id)
        .await
        .is_err());
    drop(listener);
    pool.close().await;
}
