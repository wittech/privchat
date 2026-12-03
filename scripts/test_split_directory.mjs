// PG_MODULE may point to an installed pg package. Set PRIVCHAT_TEST_DATABASE_URL
// to a maintenance database on a disposable/test server (HighGo: /highgo).
// Creates TWO uniquely named scratch databases; never migrates the supplied DB.
import assert from 'node:assert/strict';
import {readFile,readdir} from 'node:fs/promises';
const pg=(await import(process.env.PG_MODULE || 'pg')).default;
const base=process.env.PRIVCHAT_TEST_DATABASE_URL;
if(!base)throw new Error('PRIVCHAT_TEST_DATABASE_URL is required');
const admin=new pg.Client({connectionString:base,connectionTimeoutMillis:10000,query_timeout:30000});
const opened=[],created=[];
async function scratch(suffix){
 const name=`privchat_split_${process.pid}_${Date.now()}_${suffix}`;
 await admin.query(`CREATE DATABASE "${name}"`);created.push(name);
 const url=new URL(base);url.pathname='/'+name;
 const c=new pg.Client({connectionString:url.toString(),connectionTimeoutMillis:10000,query_timeout:30000});
 await c.connect();opened.push(c);return c;
}
const source=await readFile(new URL('../src/repository/casdoor_directory.rs',import.meta.url),'utf8');
const projection=source.match(/query_scalar\(r#"(INSERT INTO public\."user"[\s\S]*?)"#\)/)[1];
const nativeUpdates=[...source.matchAll(/"(UPDATE \{0\} [^"]+)"/g)].map(m=>m[1].replaceAll('{0}','public."user"'));
assert.equal(nativeUpdates.length,2,'profile and admin native SQL must be covered');
async function project(local,remote,id){
 const {rows}=await remote.query('SELECT * FROM "user" WHERE owner=$1 AND id=$2',['org',id]);
 if(!rows.length){await local.query('UPDATE "user" SET is_deleted=true WHERE owner=$1 AND id=$2',['org',id]);return;}
 const p=rows[0];
 return (await local.query(projection,['owner','id','name','phone','email','display_name','avatar','is_forbidden','is_deleted','created_time','updated_time','last_signin_time'].map(k=>p[k]))).rows[0].user_id;
}
async function consume(local,remote,{crashAfterLocal=false}={}){
 await remote.query('BEGIN');
 try{
  const {rows}=await remote.query("SELECT event_id,owner,subject,revoke_sessions FROM privchat_integration.directory_events WHERE owner='org' ORDER BY created_at,event_id LIMIT 100 FOR UPDATE SKIP LOCKED");
  for(const event of rows){
   await local.query('BEGIN');
   try{
    const fresh=await local.query('INSERT INTO privchat_directory_inbox(event_id) VALUES($1) ON CONFLICT DO NOTHING',[event.event_id]);
    if(fresh.rowCount){
     await project(local,remote,event.subject);
     if(event.revoke_sessions){
      await local.query('UPDATE privchat_devices SET session_state=3,session_version=session_version+1 WHERE user_id=(SELECT user_id FROM "user" WHERE owner=$1 AND id=$2)',[event.owner,event.subject]);
      await local.query('UPDATE privchat_refresh_tokens SET revoked_at=public.now_millis() WHERE user_id=(SELECT user_id FROM "user" WHERE owner=$1 AND id=$2) AND revoked_at IS NULL',[event.owner,event.subject]);
     }
    }
    await local.query('COMMIT');
   }catch(e){await local.query('ROLLBACK');throw e;}
   if(crashAfterLocal && event.revoke_sessions)throw new Error('simulated crash after local commit');
   await remote.query('DELETE FROM privchat_integration.directory_events WHERE event_id=$1',[event.event_id]);
  }
  await remote.query('COMMIT');
 }catch(e){await remote.query('ROLLBACK');throw e;}
}
await admin.connect();
try{
 const local=await scratch('im'),remote=await scratch('casdoor');
 for(const f of (await readdir(new URL('../migrations/',import.meta.url))).filter(n=>/^\d+.*\.sql$/.test(n)&&!n.startsWith('000')).sort()){
  await local.query('BEGIN');
  try{await local.query(await readFile(new URL('../migrations/'+f,import.meta.url),'utf8'));await local.query('COMMIT');}
  catch(e){await local.query('ROLLBACK');throw e;}
  await local.query('SET search_path=public');
 }
 await local.query("BEGIN; INSERT INTO privchat_users(user_id,username,qr_key) VALUES(42,'existing','existing-key')");
 await assert.rejects(local.query('CALL public.privchat_enable_split_directory()'),/Existing users require/);
 await local.query('ROLLBACK');
 await local.query('CALL public.privchat_enable_split_directory()');
 await assert.rejects(local.query('CALL public.privchat_enable_split_directory()'),/already exists/);
 await remote.query(`CREATE TABLE "user"(
  owner varchar(100) NOT NULL,name varchar(255) NOT NULL,id varchar(100),
  phone varchar(100),email varchar(255),display_name varchar(128),avatar text,
  is_forbidden boolean DEFAULT false,is_deleted boolean DEFAULT false,
  created_time varchar(100) DEFAULT '',updated_time varchar(100) DEFAULT '',last_signin_time varchar(100) DEFAULT '',
  password varchar(150),password_type varchar(100),password_salt varchar(100),PRIMARY KEY(owner,name));
  INSERT INTO "user"(owner,name,id,display_name) VALUES('org','alice','casdoor-string-id','Alice')`);
 await remote.query(await readFile(new URL('../integrations/casdoor/001_directory_outbox.sql',import.meta.url),'utf8'));
 await remote.query('CALL privchat_integration.install_directory(\'public."user"\'::regclass)');
 await consume(local,remote);
 const user=(await local.query('SELECT * FROM "user"')).rows[0],uid=user.user_id;
 assert.equal(user.id,'casdoor-string-id');assert.ok(BigInt(uid)>0n);
 assert.equal((await remote.query("SELECT count(*)::int AS n FROM information_schema.columns WHERE table_name='user' AND column_name IN ('user_id','user_type','privacy_settings','sync_version','qr_key','business_system_id')")).rows[0].n,0);
 assert.equal((await local.query("SELECT count(*)::int AS n FROM pg_constraint WHERE contype='f' AND confrelid='public.\"user\"'::regclass AND conparentid=0")).rows[0].n,22);
 assert.equal((await local.query("SELECT count(*)::int AS n FROM information_schema.columns WHERE table_name='user' AND column_name LIKE 'password%'")).rows[0].n,0);
 console.log('PASS: two databases; native Casdoor without IM columns; numeric mapping and 22 local FKs; no local credentials');
 await local.query('UPDATE "user" SET privacy_settings=$1 WHERE user_id=$2',[{allow_search:false},uid]);
 await remote.query('UPDATE "user" SET display_name=$1 WHERE id=$2',['Changed remotely','casdoor-string-id']);
 await consume(local,remote);
 const changed=(await local.query('SELECT * FROM "user" WHERE user_id=$1',[uid])).rows[0];
 assert.equal(changed.display_name,'Changed remotely');assert.equal(changed.user_id,uid);assert.equal(changed.qr_key,user.qr_key);
 assert.deepEqual(changed.privacy_settings,{allow_search:false});assert.ok(BigInt(changed.sync_version)>BigInt(user.sync_version));
 console.log('PASS: remote profile refresh preserves local privacy, QR, numeric identity; sync version advances');
 await remote.query('UPDATE "user" SET is_forbidden=true');
 await remote.query(nativeUpdates[0],['org','casdoor-string-id',true,'Self edit',false,'',new Date().toISOString()]);
 assert.equal((await remote.query('SELECT is_forbidden FROM "user"')).rows[0].is_forbidden,true);
 await remote.query(nativeUpdates[1],['org','casdoor-string-id',false,'',false,'',false,'',false,'',0,new Date().toISOString()]);
 assert.equal((await remote.query('SELECT is_forbidden FROM "user"')).rows[0].is_forbidden,false);
 await consume(local,remote);
 console.log('PASS: production profile/admin SQL targets native columns and profile writes preserve bans');
 // Defaults match the production schema; device and refresh rows exercise real triggers.
 await local.query("INSERT INTO privchat_devices(user_id,device_id,device_type) VALUES($1,'11111111-1111-4111-8111-111111111111','web')",[uid]);
 await local.query("INSERT INTO privchat_refresh_tokens(jti,user_id,device_id,token_hash,session_version,expires_at,created_at) VALUES('split-test',$1,'11111111-1111-4111-8111-111111111111',repeat('a',64),1,9999999999999,1)",[uid]);
 await remote.query('UPDATE "user" SET is_forbidden=true; UPDATE "user" SET is_forbidden=false');
 await assert.rejects(consume(local,remote,{crashAfterLocal:true}),/simulated crash/);
 const version=(await local.query('SELECT session_version FROM privchat_devices')).rows[0].session_version;
 await consume(local,remote);
 const device=(await local.query('SELECT session_state,session_version FROM privchat_devices')).rows[0];
 assert.equal(device.session_state,3);assert.equal(device.session_version,version);
 assert.ok((await local.query('SELECT revoked_at FROM privchat_refresh_tokens')).rows[0].revoked_at);
 assert.equal((await local.query('SELECT is_forbidden FROM "user"')).rows[0].is_forbidden,false);
 console.log('PASS: ban then unban still revokes old sessions; local-commit/remote-ack crash replay is idempotent');
 await local.query('UPDATE privchat_devices SET session_state=0');
 await local.query('UPDATE privchat_refresh_tokens SET revoked_at=NULL');
 await remote.query("UPDATE \"user\" SET password='new-private-credential'");
 const payload=(await remote.query('SELECT row_to_json(e)::text AS payload FROM privchat_integration.directory_events e')).rows;
 assert.ok(payload.every(r=>!r.payload.includes('new-private-credential')));
 await consume(local,remote);
 assert.equal((await local.query('SELECT session_state FROM privchat_devices')).rows[0].session_state,3);
 assert.ok((await local.query('SELECT revoked_at FROM privchat_refresh_tokens')).rows[0].revoked_at);
 console.log('PASS: password change revokes sessions without copying password material');
 await remote.query('DELETE FROM "user"');await consume(local,remote);
 assert.equal((await local.query('SELECT is_deleted FROM "user"')).rows[0].is_deleted,true);
 assert.equal((await local.query('SELECT user_id FROM "user"')).rows[0].user_id,uid);
 console.log('PASS: remote hard deletion retains the local identity tombstone');
 const lateUrl=new URL(base);lateUrl.pathname='/'+remote.connectionParameters.database;
 const late=new pg.Client({connectionString:lateUrl.href,connectionTimeoutMillis:10000,query_timeout:30000});
 await late.connect();opened.push(late);
 await remote.query("INSERT INTO \"user\"(owner,name,id) VALUES('org','late','late-sub'),('org','early','early-sub')");
 await consume(local,remote);
 await late.query("BEGIN; UPDATE \"user\" SET display_name='Late commit' WHERE id='late-sub'");
 await remote.query("UPDATE \"user\" SET display_name='Early commit' WHERE id='early-sub'");
 await consume(local,remote);await late.query('COMMIT');await consume(local,remote);
 assert.equal((await local.query("SELECT display_name FROM \"user\" WHERE id='late-sub'")).rows[0].display_name,'Late commit');
 assert.equal((await local.query("SELECT display_name FROM \"user\" WHERE id='early-sub'")).rows[0].display_name,'Early commit');
 console.log('PASS: a late-committing transaction is not lost behind an earlier-consumed event');
 const pagePredicate=source.match(/let predicate="([^"]+)";/)[1];
 const pageSql=`SELECT id FROM "user" WHERE ${pagePredicate} ORDER BY NULLIF(created_time,'')::timestamptz DESC NULLS LAST,id LIMIT $4 OFFSET $5`;
 await remote.query("INSERT INTO \"user\"(owner,name,id) VALUES('other-org','early','early-sub')");
 assert.deepEqual((await remote.query(pageSql,['org',0,[],1,0])).rows.map(r=>r.id),['early-sub']);
 assert.deepEqual((await remote.query(pageSql,['org',0,[],1,1])).rows.map(r=>r.id),['late-sub']);
 assert.deepEqual((await remote.query(pageSql,['org',1,['early-sub'],10,0])).rows.map(r=>r.id),['late-sub']);
 assert.deepEqual((await remote.query(pageSql,['org',2,['early-sub'],10,0])).rows.map(r=>r.id),['early-sub']);
 await assert.rejects(remote.query("INSERT INTO \"user\"(owner,name,id) VALUES('org','duplicate','early-sub')"),/duplicate key/);
 console.log('PASS: production pagination SQL respects owner, offsets and local IM type filters; owner/id uniqueness enforced');
}finally{
 await Promise.all(opened.map(c=>c.end()));
 for(const name of created.reverse())await admin.query(`DROP DATABASE "${name}"`);
 await admin.end();console.log('CLEANUP: both scratch databases removed');
}
