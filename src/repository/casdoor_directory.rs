//! Two independent pools: Casdoor owns native profiles, PrivChat owns numeric
//! identities and IM metadata. The local profile is a rebuildable JOIN projection.
use crate::error::DatabaseError;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryConfig {
    /// Name of the environment variable, not a connection string or password.
    pub database_url_env: String,
    pub organization: String,
}

#[derive(Clone)]
pub struct CasdoorDirectory {
    remote: Arc<PgPool>,
    local: Arc<PgPool>,
    table: String,
    organization: String,
}

#[derive(sqlx::FromRow)]
struct Profile {
    owner: String, id: String, name: String,
    phone: Option<String>, email: Option<String>, display_name: Option<String>, avatar: Option<String>,
    is_forbidden: bool, is_deleted: bool,
    created_time: Option<String>, updated_time: Option<String>, last_signin_time: Option<String>,
}

fn db(error: sqlx::Error) -> DatabaseError {
    DatabaseError::Database(format!("Casdoor directory operation failed: {error}"))
}

impl CasdoorDirectory {
    pub fn new(remote: Arc<PgPool>, local: Arc<PgPool>, table: &str, organization: String)
        -> anyhow::Result<Self> {
        anyhow::ensure!(!organization.is_empty(), "directory.organization is required");
        Ok(Self {remote,local,table:crate::auth::casdoor::quoted_user_table(table)?,organization})
    }

    pub async fn validate(&self) -> Result<(), DatabaseError> {
        sqlx::query(&format!("SELECT owner,id,name,phone,email,display_name,avatar,is_forbidden,is_deleted,created_time,updated_time,last_signin_time FROM {} LIMIT 0",self.table))
            .execute(self.remote.as_ref()).await.map_err(db)?;
        sqlx::query("SELECT event_id,owner,subject,revoke_sessions FROM privchat_integration.directory_events LIMIT 0")
            .execute(self.remote.as_ref()).await.map_err(db)?;
        let trigger: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid=to_regclass($1) AND tgname='privchat_directory_capture' AND tgenabled IN ('O','A'))")
            .bind(&self.table).fetch_one(self.remote.as_ref()).await.map_err(db)?;
        let local: bool=sqlx::query_scalar("SELECT COALESCE(obj_description(to_regclass('public.\"user\"'),'pg_class') LIKE 'privchat split identity v1:%',false)")
            .fetch_one(self.local.as_ref()).await.map_err(db)?;
        if !trigger || !local {
            return Err(DatabaseError::Validation("Install the Casdoor outbox and enable the PrivChat split directory before startup".into()));
        }
        Ok(())
    }

    async fn profile(&self, owner: &str, subject: &str) -> Result<Option<Profile>,DatabaseError> {
        if owner!=self.organization {return Err(DatabaseError::Forbidden("Wrong Casdoor organization".into()));}
        let rows=sqlx::query_as::<_,Profile>(&format!("SELECT owner,id,name,phone,email,display_name,avatar,COALESCE(is_forbidden,false) AS is_forbidden,COALESCE(is_deleted,false) AS is_deleted,created_time,updated_time,last_signin_time FROM {} WHERE owner=$1 AND id=$2 LIMIT 2",self.table))
            .bind(owner).bind(subject).fetch_all(self.remote.as_ref()).await.map_err(db)?;
        if rows.len()>1 {return Err(DatabaseError::Validation("Ambiguous Casdoor owner/id".into()));}
        Ok(rows.into_iter().next())
    }

    async fn lock_identity(tx: &mut Transaction<'_,Postgres>,owner: &str,subject: &str) -> Result<(),DatabaseError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("casdoor:{owner}:{subject}"))
            .execute(&mut **tx).await.map_err(db)?;
        Ok(())
    }

    async fn project(&self,tx:&mut Transaction<'_,Postgres>,owner:&str,subject:&str) -> Result<Option<i64>,DatabaseError> {
        // Read AFTER obtaining the local per-identity lock: an older concurrent
        // fetch must not overwrite a newer projection after a ban/profile edit.
        let Some(p)=self.profile(owner,subject).await? else {
            return sqlx::query_scalar("UPDATE public.\"user\" SET is_deleted=true WHERE owner=$1 AND id=$2 RETURNING user_id")
                .bind(owner).bind(subject).fetch_optional(&mut **tx).await.map_err(db);
        };
        let id=sqlx::query_scalar(r#"INSERT INTO public."user"
            (owner,id,name,phone,email,display_name,avatar,is_forbidden,is_deleted,created_time,updated_time,last_signin_time)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
            ON CONFLICT(owner,id) DO UPDATE SET name=EXCLUDED.name,phone=EXCLUDED.phone,email=EXCLUDED.email,
            display_name=EXCLUDED.display_name,avatar=EXCLUDED.avatar,is_forbidden=EXCLUDED.is_forbidden,
            is_deleted=EXCLUDED.is_deleted,created_time=EXCLUDED.created_time,updated_time=EXCLUDED.updated_time,
            last_signin_time=EXCLUDED.last_signin_time RETURNING user_id"#)
            .bind(p.owner).bind(p.id).bind(p.name).bind(p.phone).bind(p.email).bind(p.display_name).bind(p.avatar)
            .bind(p.is_forbidden).bind(p.is_deleted).bind(p.created_time).bind(p.updated_time).bind(p.last_signin_time)
            .fetch_one(&mut **tx).await.map_err(db)?;
        Ok(Some(id))
    }

    pub async fn refresh_subject(&self, owner:&str,subject:&str) -> Result<Option<u64>,DatabaseError> {
        let mut tx=self.local.begin().await.map_err(db)?;
        Self::lock_identity(&mut tx,owner,subject).await?;
        let id=self.project(&mut tx,owner,subject).await?;
        tx.commit().await.map_err(db)?;
        Ok(id.map(|id|id as u64))
    }

    async fn identity(&self,user_id:u64) -> Result<Option<(String,String)>,DatabaseError> {
        let identity:Option<(String,String)>=sqlx::query_as("SELECT owner,id FROM public.\"user\" WHERE user_id=$1")
            .bind(user_id as i64).fetch_optional(self.local.as_ref()).await.map_err(db)?;
        if identity.as_ref().is_some_and(|(owner,_)|owner!=&self.organization) {
            return Err(DatabaseError::Forbidden("Wrong Casdoor organization".into()));
        }
        Ok(identity)
    }

    pub async fn refresh_user(&self,user_id:u64) -> Result<(),DatabaseError> {
        if let Some((owner,id))=self.identity(user_id).await? {self.refresh_subject(&owner,&id).await?;}
        Ok(())
    }

    pub async fn refresh_users(&self,ids:&[u64]) -> Result<(),DatabaseError> {
        for id in ids {self.refresh_user(*id).await?;}
        Ok(())
    }

    /// Search the authority, then materialize identities for existing native users.
    /// Predicates are internal constants, never user-supplied SQL.
    pub(crate) async fn matching_user_ids(&self,predicate:&str,value:&str,limit:i64) -> Result<Vec<u64>,DatabaseError> {
        let ids:Vec<String>=sqlx::query_scalar(&format!("SELECT id FROM {} WHERE owner=$1 AND id IS NOT NULL AND id<>'' AND ({predicate}) ORDER BY id LIMIT $3",self.table))
            .bind(&self.organization).bind(value).bind(limit).fetch_all(self.remote.as_ref()).await.map_err(db)?;
        self.project_subjects(ids).await
    }

    async fn project_subjects(&self,subjects:Vec<String>) -> Result<Vec<u64>,DatabaseError> {
        let mut ids=Vec::with_capacity(subjects.len());
        for subject in subjects {
            if let Some(id)=self.refresh_subject(&self.organization,&subject).await? {ids.push(id);}
        }
        Ok(ids)
    }

    pub async fn count(&self) -> Result<usize,DatabaseError> {
        let count:i64=sqlx::query_scalar(&format!("SELECT count(*) FROM {} WHERE owner=$1 AND id IS NOT NULL AND id<>''",self.table))
            .bind(&self.organization).fetch_one(self.remote.as_ref()).await.map_err(db)?;
        usize::try_from(count).map_err(|_|DatabaseError::Validation("Directory count out of range".into()))
    }

    pub async fn page(&self,page:u32,size:u32,user_type:Option<i16>) -> Result<(Vec<u64>,u32),DatabaseError> {
        let size=size.clamp(1,200);
        let offset=u64::from(page.saturating_sub(1))*u64::from(size);
        // IM type is local metadata. Unmapped native accounts are ordinary users.
        let (mode,subjects):(i16,Vec<String>)=match user_type {
            None => (0,Vec::new()),
            Some(kind) => {
                let subjects=sqlx::query_scalar("SELECT id FROM public.\"user\" WHERE owner=$1 AND (($2::smallint=0 AND user_type<>0) OR ($2<>0 AND user_type=$2))")
                    .bind(&self.organization).bind(kind).fetch_all(self.local.as_ref()).await.map_err(db)?;
                (if kind==0 {1} else {2},subjects)
            }
        };
        let predicate="owner=$1 AND id IS NOT NULL AND id<>'' AND ($2::smallint=0 OR ($2=1 AND NOT (id=ANY($3::text[]))) OR ($2=2 AND id=ANY($3::text[])))";
        let mut tx=self.remote.begin().await.map_err(db)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await.map_err(db)?;
        let total:i64=sqlx::query_scalar(&format!("SELECT count(*) FROM {} WHERE {predicate}",self.table))
            .bind(&self.organization).bind(mode).bind(&subjects).fetch_one(&mut *tx).await.map_err(db)?;
        let subjects:Vec<String>=sqlx::query_scalar(&format!("SELECT id FROM {} WHERE {predicate} ORDER BY NULLIF(created_time,'')::timestamptz DESC NULLS LAST,id LIMIT $4 OFFSET $5",self.table))
            .bind(&self.organization).bind(mode).bind(&subjects).bind(i64::from(size)).bind(offset as i64)
            .fetch_all(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        let total=u32::try_from(total).map_err(|_|DatabaseError::Validation("Directory count out of range".into()))?;
        Ok((self.project_subjects(subjects).await?,total))
    }

    /// Administrative full-directory reads use bounded keyset pages. Normal
    /// profile reads refresh only the requested identity.
    pub async fn all_user_ids(&self) -> Result<Vec<u64>,DatabaseError> {
        let mut after=String::new();
        let mut result=Vec::new();
        loop {
            let ids:Vec<String>=sqlx::query_scalar(&format!("SELECT DISTINCT id FROM {} WHERE owner=$1 AND id>$2 ORDER BY id LIMIT 200",self.table))
                .bind(&self.organization).bind(&after).fetch_all(self.remote.as_ref()).await.map_err(db)?;
            if ids.is_empty(){break;}
            after=ids.last().unwrap().clone();
            result.extend(self.project_subjects(ids).await?);
        }
        Ok(result)
    }

    pub async fn update_profile(&self,user_id:u64,name:Option<&str>,avatar:Option<&str>) -> Result<(),DatabaseError> {
        let (owner,id)=self.identity(user_id).await?.ok_or_else(||DatabaseError::NotFound("IM identity not found".into()))?;
        let result=sqlx::query(&format!("UPDATE {0} SET display_name=CASE WHEN $3 THEN $4 ELSE display_name END,avatar=CASE WHEN $5 THEN $6 ELSE avatar END,updated_time=$7 WHERE owner=$1 AND id=$2 AND (SELECT count(*) FROM {0} WHERE owner=$1 AND id=$2)=1",self.table))
            .bind(owner).bind(id).bind(name.is_some()).bind(name.map(str::trim).unwrap_or(""))
            .bind(avatar.is_some()).bind(avatar.map(str::trim).unwrap_or(""))
            .bind(chrono::Utc::now().to_rfc3339()).execute(self.remote.as_ref()).await.map_err(db)?;
        if result.rows_affected()!=1 {return Err(DatabaseError::NotFound("Casdoor identity missing or ambiguous".into()));}
        self.refresh_user(user_id).await
    }

    pub async fn update_admin_fields(&self,user_id:u64,display_name:Option<&str>,email:Option<&str>,phone:Option<&str>,avatar:Option<&str>,status:Option<i16>) -> Result<(),DatabaseError> {
        if status.is_some_and(|s| ![0,2,3].contains(&s)) {return Err(DatabaseError::Validation("Invalid account status".into()));}
        let (owner,id)=self.identity(user_id).await?.ok_or_else(||DatabaseError::NotFound("IM identity not found".into()))?;
        let result=sqlx::query(&format!("UPDATE {0} SET display_name=CASE WHEN $3 THEN $4 ELSE display_name END,email=CASE WHEN $5 THEN $6 ELSE email END,phone=CASE WHEN $7 THEN $8 ELSE phone END,avatar=CASE WHEN $9 THEN $10 ELSE avatar END,is_forbidden=CASE WHEN $11::smallint IN (0,2) THEN $11=2 ELSE is_forbidden END,is_deleted=CASE WHEN $11::smallint=3 THEN true ELSE is_deleted END,updated_time=$12 WHERE owner=$1 AND id=$2 AND (SELECT count(*) FROM {0} WHERE owner=$1 AND id=$2)=1",self.table))
            .bind(owner).bind(id).bind(display_name.is_some()).bind(display_name.unwrap_or(""))
            .bind(email.is_some()).bind(email.unwrap_or(""))
            .bind(phone.is_some()).bind(phone.unwrap_or(""))
            .bind(avatar.is_some()).bind(avatar.unwrap_or(""))
            .bind(status).bind(chrono::Utc::now().to_rfc3339()).execute(self.remote.as_ref()).await.map_err(db)?;
        if result.rows_affected()!=1 {return Err(DatabaseError::NotFound("Casdoor identity missing or ambiguous".into()));}
        self.refresh_user(user_id).await
    }

    pub async fn is_active(&self,user_id:u64) -> Result<bool,DatabaseError> {
        self.refresh_user(user_id).await?;
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.\"user\" WHERE user_id=$1 AND NOT is_forbidden AND NOT is_deleted)")
            .bind(user_id as i64).fetch_one(self.local.as_ref()).await.map_err(db)
    }

    pub async fn is_interactive(&self,user_id:u64) -> Result<bool,DatabaseError> {
        if !self.is_active(user_id).await? {return Ok(false);}
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.\"user\" WHERE user_id=$1 AND user_type=0)")
            .bind(user_id as i64).fetch_one(self.local.as_ref()).await.map_err(db)
    }

    /// At-least-once transfer. Commit local inbox+projection+revocation BEFORE
    /// acknowledging remote rows. A crash between commits safely replays them.
    /// No sequence high-water cursor: sequence allocation order != commit order.
    pub async fn drain_once(&self) -> Result<usize,DatabaseError> {
        let mut remote=self.remote.begin().await.map_err(db)?;
        let events:Vec<(uuid::Uuid,String,String,bool)>=sqlx::query_as("SELECT event_id,owner,subject,revoke_sessions FROM privchat_integration.directory_events WHERE owner=$1 ORDER BY created_at,event_id LIMIT 100 FOR UPDATE SKIP LOCKED")
            .bind(&self.organization).fetch_all(&mut *remote).await.map_err(db)?;
        for (event,owner,subject,revoke) in &events {
            let mut local=self.local.begin().await.map_err(db)?;
            Self::lock_identity(&mut local,owner,subject).await?;
            let fresh=sqlx::query("INSERT INTO public.privchat_directory_inbox(event_id) VALUES($1) ON CONFLICT DO NOTHING")
                .bind(event).execute(&mut *local).await.map_err(db)?.rows_affected()>0;
            if fresh {
                if let Some(uid)=self.project(&mut local,owner,subject).await? {
                    if *revoke {
                        sqlx::query("UPDATE public.privchat_devices SET session_state=3,session_version=session_version+1 WHERE user_id=$1")
                            .bind(uid).execute(&mut *local).await.map_err(db)?;
                        sqlx::query("UPDATE public.privchat_refresh_tokens SET revoked_at=public.now_millis() WHERE user_id=$1 AND revoked_at IS NULL")
                            .bind(uid).execute(&mut *local).await.map_err(db)?;
                        sqlx::query("SELECT pg_notify('privchat_user_changed',$1)")
                            .bind(uid.to_string()).execute(&mut *local).await.map_err(db)?;
                    }
                }
            }
            local.commit().await.map_err(db)?;
            sqlx::query("DELETE FROM privchat_integration.directory_events WHERE event_id=$1")
                .bind(event).execute(&mut *remote).await.map_err(db)?;
        }
        remote.commit().await.map_err(db)?;
        // Once the remote acknowledgement committed, these IDs cannot replay.
        // Retain inbox rows only across the cross-database commit window.
        let acknowledged:Vec<uuid::Uuid>=events.iter().map(|event|event.0).collect();
        if !acknowledged.is_empty() {
            if let Err(error)=sqlx::query("DELETE FROM public.privchat_directory_inbox WHERE event_id=ANY($1)")
                .bind(acknowledged).execute(self.local.as_ref()).await {
                tracing::warn!(%error,"Could not prune acknowledged directory inbox entries");
            }
        }
        Ok(events.len())
    }
}
