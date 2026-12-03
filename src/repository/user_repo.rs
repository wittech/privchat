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

//! Direct Casdoor user repository. No legacy table or compatibility view.
use crate::{error::DatabaseError, model::user::User};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::sync::Arc;

#[derive(Clone)]
pub struct UserRepository {
    pool: Arc<PgPool>,
    external_identity: bool,
    directory: Option<Arc<super::casdoor_directory::CasdoorDirectory>>,
}
pub struct RelatedUserSyncEntry {
    pub user: User,
    pub sync_version: u64,
}
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct GroupMemberUserProjection {
    pub user_id: i64,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub avatar: Option<String>,
    pub user_type: i16,
}

// Never select password/password_type/password_salt from Casdoor.
const COLUMNS: &str = "user_id,owner,id,name,phone,email,display_name,avatar,user_type,
    is_forbidden,is_deleted,privacy_settings,created_time,updated_time,last_signin_time,
    business_system_id,sync_version,qr_key";
#[derive(sqlx::FromRow)]
struct CasdoorUserRow {
    user_id: i64,
    owner: String,
    id: Option<String>,
    name: String,
    phone: Option<String>,
    email: Option<String>,
    display_name: Option<String>,
    avatar: Option<String>,
    user_type: i16,
    is_forbidden: Option<bool>,
    is_deleted: Option<bool>,
    privacy_settings: serde_json::Value,
    created_time: Option<String>,
    updated_time: Option<String>,
    last_signin_time: Option<String>,
    business_system_id: Option<String>,
    sync_version: i64,
    qr_key: String,
}
fn parse_time(value: Option<&str>) -> Result<Option<DateTime<Utc>>, DatabaseError> {
    value
        .filter(|s| !s.is_empty())
        .map(|s| {
            DateTime::parse_from_rfc3339(s)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|_| DatabaseError::Database("Invalid Casdoor RFC3339 timestamp".into()))
        })
        .transpose()
}

#[cfg(test)]
mod native_time_tests {
    use super::*;
    #[test]
    fn casdoor_time_parsing_is_explicit_and_timezone_aware() {
        assert_eq!(
            parse_time(Some("2026-11-29T08:00:00+08:00")).unwrap(),
            parse_time(Some("2026-11-29T00:00:00Z")).unwrap()
        );
        assert_eq!(parse_time(None).unwrap(), None);
        assert_eq!(parse_time(Some("")).unwrap(), None);
        assert!(parse_time(Some("2026-11-29 08:00:00")).is_err());
        assert!(parse_time(Some("not-a-time")).is_err());
    }
}
impl TryFrom<CasdoorUserRow> for User {
    type Error = DatabaseError;
    fn try_from(r: CasdoorUserRow) -> Result<Self, Self::Error> {
        if r.user_id <= 0 || r.sync_version < 0 {
            return Err(DatabaseError::Database(
                "Invalid Casdoor numeric identity/version".into(),
            ));
        }
        let created_time = parse_time(r.created_time.as_deref())?.unwrap_or(DateTime::UNIX_EPOCH);
        Ok(Self {
            user_id: r.user_id as u64,
            owner: r.owner,
            id: r.id.unwrap_or_default(),
            name: Some(r.name),
            phone: r.phone.filter(|s| !s.is_empty()),
            email: r.email.filter(|s| !s.is_empty()),
            display_name: r.display_name,
            avatar: r.avatar,
            user_type: r.user_type,
            is_forbidden: r.is_forbidden.unwrap_or(false),
            is_deleted: r.is_deleted.unwrap_or(false),
            privacy_settings: r.privacy_settings,
            created_time,
            updated_time: parse_time(r.updated_time.as_deref())?.unwrap_or(created_time),
            last_signin_time: parse_time(r.last_signin_time.as_deref())?,
            business_system_id: r.business_system_id,
            sync_version: r.sync_version as u64,
            qr_key: r.qr_key,
        })
    }
}
fn db_error(error: sqlx::Error) -> DatabaseError {
    if let sqlx::Error::Database(ref e) = error {
        if e.code().as_deref() == Some("23505") {
            return DatabaseError::DuplicateEntry(
                e.constraint().unwrap_or("casdoor_unique").into(),
            );
        }
    }
    DatabaseError::Database(format!("Casdoor user query failed: {error}"))
}
impl UserRepository {
    pub async fn validate_directory(pool: &PgPool, table: &str) -> Result<(), DatabaseError> {
        let physical:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM pg_class
            WHERE oid=to_regclass($1) AND relkind IN ('r','p'))
            AND to_regclass('"user"')=to_regclass($1)
            AND EXISTS(SELECT 1 FROM pg_constraint WHERE conrelid='public.privchat_devices'::regclass
                AND contype='f' AND confrelid=to_regclass($1))"#)
            .bind(table).fetch_one(pool).await.map_err(db_error)?;
        if !physical {
            return Err(DatabaseError::Validation(
                "Complete the physical Casdoor user cutover before starting PrivChat".into(),
            ));
        }
        sqlx::query(
            r#"SELECT user_id,owner,id,name,avatar,is_forbidden,is_deleted,created_time,
            updated_time,last_signin_time,privacy_settings,sync_version,business_system_id,qr_key
            FROM "user" LIMIT 0"#,
        )
        .execute(pool)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Constructor for repository tests/provisioning tools. The server always
    /// enables external_identity, so account creation belongs to Casdoor.
    pub fn new(pool: Arc<PgPool>) -> Self {
        Self {
            pool,
            external_identity: false,
            directory: None,
        }
    }
    pub fn with_external_identity(mut self, external: bool) -> Self {
        self.external_identity = external;
        self
    }
    pub fn uses_external_identity(&self) -> bool {
        self.external_identity
    }
    pub fn directory(&self) -> Option<&Arc<super::casdoor_directory::CasdoorDirectory>> {
        self.directory.as_ref()
    }
    pub fn with_directory(mut self,directory:Option<Arc<super::casdoor_directory::CasdoorDirectory>>) -> Self {
        self.directory=directory;
        self
    }
    async fn find_unique(
        &self,
        predicate: &str,
        value: &str,
    ) -> Result<Option<User>, DatabaseError> {
        if let Some(directory)=&self.directory {
            let ids=directory.matching_user_ids(&predicate.replace("$1","$2"),value,2).await?;
            if ids.len()>1 {return Err(DatabaseError::DuplicateEntry("Ambiguous Casdoor identity; use user_id".into()));}
            return Ok(self.projected_users(&ids).await?.into_iter().next());
        }
        let sql = format!(r#"SELECT {COLUMNS} FROM "user" WHERE {predicate} LIMIT 2"#);
        let rows = sqlx::query_as::<_, CasdoorUserRow>(&sql)
            .bind(value)
            .fetch_all(self.pool.as_ref())
            .await
            .map_err(db_error)?;
        if rows.len() > 1 {
            return Err(DatabaseError::DuplicateEntry(
                "Ambiguous Casdoor identity; use user_id".into(),
            ));
        }
        rows.into_iter().next().map(User::try_from).transpose()
    }
    pub async fn find_by_id(&self, user_id: u64) -> Result<Option<User>, DatabaseError> {
        if let Some(directory)=&self.directory {directory.refresh_user(user_id).await?;}
        sqlx::query_as::<_, CasdoorUserRow>(&format!(
            r#"SELECT {COLUMNS} FROM "user" WHERE user_id=$1"#
        ))
        .bind(user_id as i64)
        .fetch_optional(self.pool.as_ref())
        .await
        .map_err(db_error)?
        .map(User::try_from)
        .transpose()
    }
    async fn projected_users(&self,ids:&[u64]) -> Result<Vec<User>,DatabaseError> {
        let ids:Vec<i64>=ids.iter().map(|id|*id as i64).collect();
        let rows=sqlx::query_as::<_,CasdoorUserRow>(&format!(r#"SELECT {COLUMNS} FROM "user" WHERE user_id=ANY($1) ORDER BY array_position($1::bigint[],user_id)"#))
            .bind(ids).fetch_all(self.pool.as_ref()).await.map_err(db_error)?;
        rows.into_iter().map(User::try_from).collect()
    }
    pub async fn find_by_username(&self, name: &str) -> Result<Option<User>, DatabaseError> {
        self.find_unique("lower(name)=lower($1)", name).await
    }
    pub async fn find_by_phone(&self, phone: &str) -> Result<Option<User>, DatabaseError> {
        self.find_unique("NULLIF(phone,'')=$1", phone).await
    }
    pub async fn find_by_email(&self, email: &str) -> Result<Option<User>, DatabaseError> {
        self.find_unique("lower(NULLIF(email,''))=lower($1)", email)
            .await
    }
    pub async fn find_group_member_projections(
        &self,
        user_ids: &[u64],
    ) -> Result<Vec<GroupMemberUserProjection>, DatabaseError> {
        if let Some(directory)=&self.directory {directory.refresh_users(user_ids).await?;}
        let ids: Vec<i64> = user_ids.iter().map(|i| *i as i64).collect();
        sqlx::query_as(r#"SELECT user_id,name,display_name,avatar,user_type FROM "user" WHERE user_id=ANY($1)"#)
            .bind(ids).fetch_all(self.pool.as_ref()).await.map_err(db_error)
    }
    async fn insert(&self, user: &User, explicit_id: bool) -> Result<User, DatabaseError> {
        if self.external_identity {
            return Err(DatabaseError::Forbidden(
                "Provision accounts in Casdoor".into(),
            ));
        }
        let row=sqlx::query_as::<_,CasdoorUserRow>(&format!(r#"INSERT INTO "user"
            (user_id,owner,id,name,phone,email,display_name,avatar,user_type,is_forbidden,is_deleted,
             privacy_settings,created_time,updated_time,last_signin_time,business_system_id,qr_key)
            VALUES(COALESCE($1,nextval('public.casdoor_user_id_seq')), $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
            RETURNING {COLUMNS}"#))
            .bind(if explicit_id {Some(user.user_id as i64)} else {None})
            .bind(&user.owner).bind(&user.id).bind(&user.name).bind(&user.phone).bind(&user.email)
            .bind(&user.display_name).bind(&user.avatar).bind(user.user_type).bind(user.is_forbidden).bind(user.is_deleted)
            .bind(&user.privacy_settings).bind(user.created_time.to_rfc3339()).bind(user.updated_time.to_rfc3339())
            .bind(user.last_signin_time.map(|dt|dt.to_rfc3339())).bind(&user.business_system_id).bind(&user.qr_key)
            .fetch_one(self.pool.as_ref()).await.map_err(db_error)?;
        row.try_into()
    }
    pub async fn create(&self, user: &User) -> Result<User, DatabaseError> {
        self.insert(user, false).await
    }
    pub async fn create_with_id(&self, user: &User) -> Result<User, DatabaseError> {
        self.insert(user, true).await
    }
    pub async fn update(&self, user: &User) -> Result<User, DatabaseError> {
        if self.directory.is_some() {
            return Err(DatabaseError::Forbidden("Manage account credentials, contact details and status in Casdoor; use update_profile for nickname/avatar".into()));
        }
        let row = sqlx::query_as::<_, CasdoorUserRow>(&format!(
            r#"UPDATE "user" SET
            phone=$2,email=$3,display_name=$4,avatar=$5,user_type=$6,is_forbidden=$7,is_deleted=$8,
            privacy_settings=$9,updated_time=$10,last_signin_time=$11,business_system_id=$12
            WHERE user_id=$1 RETURNING {COLUMNS}"#
        ))
        .bind(user.user_id as i64)
        .bind(&user.phone)
        .bind(&user.email)
        .bind(&user.display_name)
        .bind(&user.avatar)
        .bind(user.user_type)
        .bind(user.is_forbidden)
        .bind(user.is_deleted)
        .bind(&user.privacy_settings)
        .bind(user.updated_time.to_rfc3339())
        .bind(user.last_signin_time.map(|dt| dt.to_rfc3339()))
        .bind(&user.business_system_id)
        .fetch_optional(self.pool.as_ref())
        .await
        .map_err(db_error)?
        .ok_or_else(|| DatabaseError::NotFound("Casdoor user not found".into()))?;
        row.try_into()
    }
    /// A self-service profile write must never replay stale Casdoor credentials,
    /// privacy settings or account flags from a previous read.
    pub async fn update_profile(
        &self,
        user_id: u64,
        display_name: Option<&str>,
        avatar: Option<&str>,
    ) -> Result<User, DatabaseError> {
        if let Some(directory)=&self.directory {
            directory.update_profile(user_id,display_name,avatar).await?;
            return self.find_by_id(user_id).await?.ok_or_else(||DatabaseError::NotFound("Casdoor user not found".into()));
        }
        let row = sqlx::query_as::<_, CasdoorUserRow>(&format!(
            r#"UPDATE "user" SET
            display_name=CASE WHEN $2 THEN NULLIF($3,'') ELSE display_name END,
            avatar=CASE WHEN $4 THEN NULLIF($5,'') ELSE avatar END,
            updated_time=$6 WHERE user_id=$1 RETURNING {COLUMNS}"#
        ))
        .bind(user_id as i64)
        .bind(display_name.is_some())
        .bind(display_name.map(str::trim))
        .bind(avatar.is_some())
        .bind(avatar.map(str::trim))
        .bind(Utc::now().to_rfc3339())
        .fetch_optional(self.pool.as_ref())
        .await
        .map_err(db_error)?
        .ok_or_else(|| DatabaseError::NotFound("Casdoor user not found".into()))?;
        row.try_into()
    }
    pub async fn update_last_login(
        &self,
        user_id: u64,
        _timestamp: u64,
    ) -> Result<(), DatabaseError> {
        if self.directory.is_some() {return Ok(());} // Casdoor owns sign-in bookkeeping.
        let now = Utc::now().to_rfc3339();
        let result = sqlx::query(
            r#"UPDATE "user" SET last_signin_time=$2,updated_time=$2 WHERE user_id=$1"#,
        )
        .bind(user_id as i64)
        .bind(now)
        .execute(self.pool.as_ref())
        .await
        .map_err(db_error)?;
        if result.rows_affected() == 0 {
            return Err(DatabaseError::NotFound("Casdoor user not found".into()));
        }
        Ok(())
    }
    pub async fn find_related_since(
        &self,
        user_ids: &[u64],
        since: u64,
        limit: u32,
    ) -> Result<Vec<RelatedUserSyncEntry>, DatabaseError> {
        if let Some(directory)=&self.directory {directory.refresh_users(user_ids).await?;}
        let ids: Vec<i64> = user_ids.iter().map(|i| *i as i64).collect();
        let rows = sqlx::query_as::<_, CasdoorUserRow>(&format!(
            r#"SELECT {COLUMNS} FROM "user"
            WHERE user_id=ANY($1) AND sync_version>$2 ORDER BY sync_version,user_id LIMIT $3"#
        ))
        .bind(ids)
        .bind(since as i64)
        .bind(limit.clamp(1, 200) as i64)
        .fetch_all(self.pool.as_ref())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|r| {
                let sync_version = r.sync_version as u64;
                Ok(RelatedUserSyncEntry {
                    user: r.try_into()?,
                    sync_version,
                })
            })
            .collect()
    }
    pub async fn find_all_paginated(
        &self,
        page: u32,
        page_size: u32,
        user_type: Option<i16>,
    ) -> Result<(Vec<User>, u32), DatabaseError> {
        if let Some(directory)=&self.directory {
            let (ids,total)=directory.page(page,page_size,user_type).await?;
            return Ok((self.projected_users(&ids).await?,total));
        }
        let size = page_size.clamp(1, 200);
        let offset = u64::from(page.saturating_sub(1)) * u64::from(size);
        let rows=sqlx::query_as::<_,CasdoorUserRow>(&format!(r#"SELECT {COLUMNS} FROM "user"
            WHERE ($3::smallint IS NULL OR user_type=$3)
            ORDER BY COALESCE(public.privchat_casdoor_millis(created_time),0) DESC,user_id LIMIT $1 OFFSET $2"#))
            .bind(size as i64).bind(offset as i64).bind(user_type).fetch_all(self.pool.as_ref()).await.map_err(db_error)?;
        let count: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM "user" WHERE ($1::smallint IS NULL OR user_type=$1)"#,
        )
        .bind(user_type)
        .fetch_one(self.pool.as_ref())
        .await
        .map_err(db_error)?;
        Ok((
            rows.into_iter()
                .map(User::try_from)
                .collect::<Result<_, _>>()?,
            count as u32,
        ))
    }
    pub async fn find_all(&self) -> Result<Vec<User>, DatabaseError> {
        if let Some(directory)=&self.directory {return self.projected_users(&directory.all_user_ids().await?).await;}
        let rows = sqlx::query_as::<_, CasdoorUserRow>(&format!(
            r#"SELECT {COLUMNS} FROM "user" ORDER BY user_id"#
        ))
        .fetch_all(self.pool.as_ref())
        .await
        .map_err(db_error)?;
        rows.into_iter().map(User::try_from).collect()
    }
    pub async fn search(&self, query: &str) -> Result<Vec<User>, DatabaseError> {
        if let Some(directory)=&self.directory {
            let ids=directory.matching_user_ids("NOT COALESCE(is_forbidden,false) AND NOT COALESCE(is_deleted,false) AND (name ILIKE $2 OR display_name ILIKE $2 OR email ILIKE $2 OR phone ILIKE $2)",&format!("%{query}%"),50).await?;
            return self.projected_users(&ids).await;
        }
        let rows = sqlx::query_as::<_, CasdoorUserRow>(&format!(
            r#"SELECT {COLUMNS} FROM "user" WHERE
            NOT COALESCE(is_forbidden,false) AND NOT COALESCE(is_deleted,false)
            AND (name ILIKE $1 OR display_name ILIKE $1 OR email ILIKE $1 OR phone ILIKE $1)
            ORDER BY user_id LIMIT 50"#
        ))
        .bind(format!("%{query}%"))
        .fetch_all(self.pool.as_ref())
        .await
        .map_err(db_error)?;
        rows.into_iter().map(User::try_from).collect()
    }
    pub async fn count(&self) -> Result<usize, DatabaseError> {
        if let Some(directory)=&self.directory {return directory.count().await;}
        let n: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM "user""#)
            .fetch_one(self.pool.as_ref())
            .await
            .map_err(db_error)?;
        Ok(n as usize)
    }
    pub async fn exists(&self, user_id: u64) -> Result<bool, DatabaseError> {
        if let Some(directory)=&self.directory {directory.refresh_user(user_id).await?;}
        sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "user" WHERE user_id=$1)"#)
            .bind(user_id as i64)
            .fetch_one(self.pool.as_ref())
            .await
            .map_err(db_error)
    }
    pub async fn delete(&self, user_id: u64) -> Result<(), DatabaseError> {
        if let Some(directory)=&self.directory {
            return directory.update_admin_fields(user_id,None,None,None,None,Some(3)).await;
        }
        sqlx::query(r#"UPDATE "user" SET is_deleted=true,updated_time=$2 WHERE user_id=$1"#)
            .bind(user_id as i64)
            .bind(Utc::now().to_rfc3339())
            .execute(self.pool.as_ref())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}
