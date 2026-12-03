mod common;
use privchat::repository::{casdoor_directory::CasdoorDirectory,UserRepository};
use sqlx::{Executor,PgPool};
use std::sync::Arc;

#[tokio::test]
async fn native_casdoor_ids_and_business_metadata_live_in_different_databases() {
    let business=common::ScratchDatabase::create("split_im").await.expect("test database required");
    let authority=common::ScratchDatabase::create("split_id").await.expect("test database required");
    let mut conn=business.connect().await;
    privchat::migrate::apply_pending(&mut conn, |_|{}).await.unwrap();
    conn.execute("CALL public.privchat_enable_split_directory()").await.unwrap();
    let local=Arc::new(PgPool::connect(&business.url()).await.unwrap());
    let remote=Arc::new(PgPool::connect(&authority.url()).await.unwrap());
    remote.execute(r#"CREATE TABLE "user" (
        owner text NOT NULL,name text NOT NULL,id text,
        phone text,email text,display_name text,avatar text,
        is_forbidden boolean DEFAULT false,is_deleted boolean DEFAULT false,
        created_time text DEFAULT '',updated_time text DEFAULT '',last_signin_time text DEFAULT '',
        password text,password_salt text,password_type text,PRIMARY KEY(owner,name));
        INSERT INTO "user"(owner,name,id,display_name) VALUES('org','alice','stable-sub','Alice')"#).await.unwrap();
    remote.execute(include_str!("../integrations/casdoor/001_directory_outbox.sql")).await.unwrap();
    remote.execute(r#"CALL privchat_integration.install_directory('public."user"'::regclass)"#).await.unwrap();
    let directory=Arc::new(CasdoorDirectory::new(remote.clone(),local.clone(),"public.user","org".into()).unwrap());
    directory.validate().await.unwrap();
    while directory.drain_once().await.unwrap()>0 {}
    let uid=directory.refresh_subject("org","stable-sub").await.unwrap().unwrap();
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM privchat_directory_inbox").fetch_one(local.as_ref()).await.unwrap(),0);
    let users=Arc::new(UserRepository::new(local.clone()).with_external_identity(true).with_directory(Some(directory.clone())));
    let user=users.find_by_id(uid).await.unwrap().unwrap();
    assert_eq!(user.id,"stable-sub");
    sqlx::query(r#"UPDATE "user" SET privacy_settings='{"allow_search":false}' WHERE user_id=$1"#)
        .bind(uid as i64).execute(local.as_ref()).await.unwrap();
    remote.execute(r#"UPDATE "user" SET display_name='Remote edit'"#).await.unwrap();
    let updated=users.find_by_id(uid).await.unwrap().unwrap();
    assert_eq!(updated.display_name.as_deref(),Some("Remote edit"));
    assert_eq!(updated.privacy_settings["allow_search"],false);
    assert_eq!(updated.qr_key,user.qr_key);
    users.update_profile(uid,Some("Profile write"),None).await.unwrap();
    assert_eq!(sqlx::query_scalar::<_,String>(r#"SELECT display_name FROM "user""#).fetch_one(remote.as_ref()).await.unwrap(),"Profile write");
    assert!(users.update(&user).await.is_err()); // No stale full-object authority writes.
    assert!(remote.execute(r#"INSERT INTO "user"(owner,name,id) VALUES('org','duplicate','stable-sub')"#).await.is_err());
    remote.execute(r#"INSERT INTO "user"(owner,name,id) VALUES('other-org','alice','stable-sub')"#).await.unwrap();
    assert_eq!(users.count().await.unwrap(),1);
    remote.execute(r#"UPDATE "user" SET name='renamed' WHERE owner='org'"#).await.unwrap();
    assert!(users.find_by_username("alice").await.unwrap().is_none());
    assert_eq!(users.find_by_username("renamed").await.unwrap().unwrap().user_id,uid);
    assert_eq!(users.find_all_paginated(1,10,Some(0)).await.unwrap().1,1);
    sqlx::query(r#"UPDATE "user" SET user_type=2 WHERE user_id=$1"#).bind(uid as i64).execute(local.as_ref()).await.unwrap();
    assert_eq!(users.find_all_paginated(1,10,Some(0)).await.unwrap().1,0);
    assert_eq!(users.find_all_paginated(1,10,Some(2)).await.unwrap().1,1);
    while directory.drain_once().await.unwrap()>0 {}
    sqlx::query("INSERT INTO privchat_devices(user_id,device_id,device_type) VALUES($1,'11111111-1111-4111-8111-111111111111','web')")
        .bind(uid as i64).execute(local.as_ref()).await.unwrap();
    remote.execute(r#"UPDATE "user" SET is_forbidden=true; UPDATE "user" SET is_forbidden=false"#).await.unwrap();
    while directory.drain_once().await.unwrap()>0 {}
    assert_eq!(sqlx::query_scalar::<_,i16>("SELECT session_state FROM privchat_devices").fetch_one(local.as_ref()).await.unwrap(),3);
    assert!(directory.is_active(uid).await.unwrap());
    let admin=privchat::service::AdminService::new(
        users.clone(),
        Arc::new(privchat::auth::DeviceManagerDb::new(local.clone())),
        Arc::new(privchat::infra::ConnectionManager::new()),
        Arc::new(privchat::service::ChannelService::new_with_repository(Arc::new(privchat::repository::PgChannelRepository::new(local.clone())))),
        Arc::new(privchat::repository::PgMessageRepository::new(local.clone())),
    );
    assert_eq!(admin.suspend_user(uid,"split directory regression").await.unwrap().previous_status,0);
    assert!(sqlx::query_scalar::<_,bool>(r#"SELECT is_forbidden FROM "user" WHERE owner='org'"#).fetch_one(remote.as_ref()).await.unwrap());
    assert!(!directory.is_active(uid).await.unwrap());
    assert_eq!(admin.unsuspend_user(uid).await.unwrap().previous_status,2);
    assert!(!sqlx::query_scalar::<_,bool>(r#"SELECT is_forbidden FROM "user" WHERE owner='org'"#).fetch_one(remote.as_ref()).await.unwrap());
    assert!(directory.is_active(uid).await.unwrap());
    let restored=users.find_by_id(uid).await.unwrap().unwrap();
    assert_eq!(restored.display_name.as_deref(),Some("Profile write"));
    assert_eq!(restored.privacy_settings["allow_search"],false);
    assert_eq!(restored.qr_key,user.qr_key);
    assert_ne!(sqlx::query_scalar::<_,i16>("SELECT session_state FROM privchat_devices").fetch_one(local.as_ref()).await.unwrap(),0);
    remote.execute(r#"DELETE FROM "user""#).await.unwrap();
    while directory.drain_once().await.unwrap()>0 {}
    assert!(!directory.is_active(uid).await.unwrap());
    assert!(users.find_by_username("renamed").await.unwrap().is_none());
    assert!(users.search("renamed").await.unwrap().is_empty());
    assert_eq!(users.count().await.unwrap(),0);
    assert!(users.find_all().await.unwrap().is_empty());
    assert!(users.update_profile(uid,Some("must-not-write"),None).await.is_err());
    assert_eq!(users.find_by_id(uid).await.unwrap().unwrap().user_id,uid);
    remote.close().await;
    assert!(directory.is_active(uid).await.is_err()); // Authority outage must not use stale projection.
    local.close().await;
}
