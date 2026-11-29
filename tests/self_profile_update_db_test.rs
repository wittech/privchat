// 自助改资料的真库测试（account/profile/update）。
//
// 为什么要真库：这条路径此前是个「返回 success 但什么都不写」的桩，而桩也能让
// 任何纯函数测试通过。真正要证明的两件事都只有数据库能回答——值写进去了，
// 以及 sync_version 被推进了（多端就是靠它把新昵称同步过去的）。
use sqlx::Row;

async fn pool() -> Option<sqlx::PgPool> {
    let url = privchat::require_test_database_url()?;
    sqlx::PgPool::connect(&url).await.ok()
}

async fn seed_user(p: &sqlx::PgPool, user_id: i64, username: &str) {
    sqlx::query(
        "INSERT INTO \"user\" (owner, id, user_id, name, qr_key, created_time, updated_time) VALUES ('privchat', gen_random_uuid()::text, $1, $2, 'qr-' || $1::text, '1970-01-01T00:00:00Z', '1970-01-01T00:00:00Z')
         ON CONFLICT (user_id) DO UPDATE SET name = EXCLUDED.name, display_name = NULL",
    )
    .bind(user_id)
    .bind(username)
    .execute(p)
    .await
    .expect("seed user");
}

async fn read(p: &sqlx::PgPool, user_id: i64) -> (Option<String>, i64) {
    let row = sqlx::query("SELECT display_name, sync_version FROM \"user\" WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(p)
        .await
        .expect("read user");
    (row.get("display_name"), row.get("sync_version"))
}

#[tokio::test]
async fn setting_a_nickname_persists_and_bumps_sync_version() {
    let Some(p) = pool().await else { return };
    let user_id = 910_001i64;
    seed_user(&p, user_id, "selfprofile1").await;
    let (before_name, before_version) = read(&p, user_id).await;
    assert_eq!(before_name, None, "新账号没有昵称");

    let service = privchat::service::UserService::new(std::sync::Arc::new(
        privchat::repository::UserRepository::new(std::sync::Arc::new(p.clone())),
    ));
    service
        .update_own_profile(user_id as u64, Some("张三".to_string()), None)
        .await
        .expect("update own profile");

    let (after_name, after_version) = read(&p, user_id).await;
    assert_eq!(after_name, Some("张三".to_string()));
    // 🔴 多端同步的唯一游标。写了值但 sync_version 没动 = 别的设备永远看不到。
    assert!(
        after_version > before_version,
        "sync_version 没有推进：{before_version} → {after_version}"
    );
}

/// 空昵称是「清空」，而且不能顺手把用户名一起清了。
#[tokio::test]
async fn clearing_the_nickname_keeps_the_username() {
    let Some(p) = pool().await else { return };
    let user_id = 910_002i64;
    seed_user(&p, user_id, "selfprofile2").await;

    let service = privchat::service::UserService::new(std::sync::Arc::new(
        privchat::repository::UserRepository::new(std::sync::Arc::new(p.clone())),
    ));
    service
        .update_own_profile(user_id as u64, Some("有昵称".to_string()), None)
        .await
        .expect("set");
    service
        .update_own_profile(user_id as u64, Some("   ".to_string()), None)
        .await
        .expect("clear");

    let row = sqlx::query("SELECT name, display_name FROM \"user\" WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(&p)
        .await
        .expect("read");
    assert_eq!(row.get::<Option<String>, _>("display_name"), None);
    assert_eq!(
        row.get::<Option<String>, _>("name"),
        Some("selfprofile2".to_string()),
        "清昵称不得动用户名——那是登录凭证"
    );
}

/// 只改头像时不能把昵称抹掉：`None` 是「本次不改」，不是「清空」。
#[tokio::test]
async fn updating_only_the_avatar_leaves_the_nickname_alone() {
    let Some(p) = pool().await else { return };
    let user_id = 910_003i64;
    seed_user(&p, user_id, "selfprofile3").await;

    let service = privchat::service::UserService::new(std::sync::Arc::new(
        privchat::repository::UserRepository::new(std::sync::Arc::new(p.clone())),
    ));
    service
        .update_own_profile(user_id as u64, Some("保留我".to_string()), None)
        .await
        .expect("set nickname");
    service
        .update_own_profile(
            user_id as u64,
            None,
            Some("https://example.com/a.png".to_string()),
        )
        .await
        .expect("set avatar");

    let row = sqlx::query("SELECT display_name, avatar FROM \"user\" WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(&p)
        .await
        .expect("read");
    assert_eq!(
        row.get::<Option<String>, _>("display_name"),
        Some("保留我".to_string())
    );
    assert_eq!(
        row.get::<Option<String>, _>("avatar"),
        Some("https://example.com/a.png".to_string())
    );
}

#[tokio::test]
async fn a_waiting_profile_write_cannot_undo_a_concurrent_casdoor_ban() {
    let Some(p) = pool().await else { return };
    let user_id = 910_004i64;
    seed_user(&p, user_id, "selfprofile4").await;
    sqlx::query("UPDATE \"user\" SET is_forbidden=false WHERE user_id=$1")
        .bind(user_id)
        .execute(&p)
        .await
        .unwrap();
    let mut tx = p.begin().await.unwrap();
    sqlx::query("SELECT user_id FROM \"user\" WHERE user_id=$1 FOR UPDATE")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let service = privchat::service::UserService::new(std::sync::Arc::new(
        privchat::repository::UserRepository::new(std::sync::Arc::new(p.clone())),
    ));
    let update = tokio::spawn(async move {
        service
            .update_own_profile(user_id as u64, Some("新昵称".into()), None)
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database()
                 AND pid<>pg_backend_pid() AND wait_event_type='Lock'
                 AND query LIKE '%UPDATE \"user\" SET%')",
            )
            .fetch_one(&p)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("profile writer must wait on the locked user row");
    sqlx::query(
        "UPDATE \"user\" SET is_forbidden=true,email='casdoor-new@example.com' WHERE user_id=$1",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let updated = update.await.unwrap().unwrap();
    assert!(
        updated.is_forbidden,
        "profile update must preserve the Casdoor ban"
    );
    assert_eq!(updated.email.as_deref(), Some("casdoor-new@example.com"));
    assert_eq!(updated.display_name.as_deref(), Some("新昵称"));
    let forbidden: bool = sqlx::query_scalar("SELECT is_forbidden FROM \"user\" WHERE user_id=$1")
        .bind(user_id)
        .fetch_one(&p)
        .await
        .unwrap();
    assert!(forbidden);
}
