// npm install --prefix /tmp/privchat-pg-test @electric-sql/pglite
// PGLITE_MODULE=/tmp/privchat-pg-test/node_modules/@electric-sql/pglite/dist/index.js node scripts/test_casdoor_cutover.mjs
import assert from 'node:assert/strict';
import { readFile, readdir } from 'node:fs/promises';
async function database() {
 if (!process.env.PRIVCHAT_CUTOVER_DATABASE_URL) {
  const { PGlite } = await import(process.env.PGLITE_MODULE || '@electric-sql/pglite');
  return new PGlite();
 }
 const pg = (await import(process.env.PG_MODULE || 'pg')).default;
 // Test fixture IDs/timestamps are exactly representable as JS numbers.
 pg.types.setTypeParser(20, value=>Number(value));
 const admin = new pg.Client({connectionString:process.env.PRIVCHAT_CUTOVER_DATABASE_URL});
 await admin.connect();
 const name='privchat_cutover_'+process.pid+'_'+Date.now();
 await admin.query('CREATE DATABASE "'+name+'"');
 const url=new URL(process.env.PRIVCHAT_CUTOVER_DATABASE_URL); url.pathname='/'+name;
 const client=new pg.Client({connectionString:url.toString()}); await client.connect();
 return {
  exec: sql=>client.query(sql),
  query: (sql,params)=>client.query(sql,params),
  close: async()=>{await client.end(); await admin.query('DROP DATABASE "'+name+'"'); await admin.end();}
 };
}
const migration = await readFile(new URL('../migrations/006_casdoor_user_cutover.sql', import.meta.url), 'utf8');
const fixture = `
CREATE SCHEMA casdoor;
CREATE FUNCTION public.now_millis() RETURNS bigint LANGUAGE sql AS $$ SELECT (extract(epoch FROM now())*1000)::bigint $$;
CREATE SEQUENCE privchat_users_user_id_seq;
CREATE SEQUENCE privchat_user_entity_sync_version_seq;
CREATE TABLE privchat_users (
 user_id bigint PRIMARY KEY DEFAULT nextval('privchat_users_user_id_seq'), username varchar(64),
 phone varchar(20),email varchar(255),password_hash varchar(255),display_name varchar(128),avatar_url text,
 user_type smallint DEFAULT 0,status smallint DEFAULT 0,privacy_settings jsonb DEFAULT '{}',
 created_at bigint DEFAULT 1,updated_at bigint DEFAULT 1,last_active_at bigint,
 sync_version bigint DEFAULT nextval('privchat_user_entity_sync_version_seq'),
 business_system_id varchar(64),qr_key varchar(16) NOT NULL UNIQUE);
ALTER SEQUENCE privchat_users_user_id_seq OWNED BY privchat_users.user_id;
CREATE TABLE privchat_devices(user_id bigint REFERENCES privchat_users(user_id) ON DELETE CASCADE,
 session_state smallint DEFAULT 0,session_version bigint DEFAULT 1);
CREATE TABLE privchat_refresh_tokens(user_id bigint,revoked_at bigint);
CREATE TABLE messages(id bigint,user_id bigint REFERENCES privchat_users(user_id),bucket int,
 PRIMARY KEY(id,bucket)) PARTITION BY RANGE(bucket);
CREATE TABLE messages_1 PARTITION OF messages FOR VALUES FROM(0) TO(10);
CREATE TABLE casdoor."user" (
 owner text,name text,id text,password text,password_type text,password_salt text,phone text,email text,
 display_name text,avatar text,is_forbidden boolean DEFAULT false,is_deleted boolean DEFAULT false,
 created_time text DEFAULT '2026-11-29T08:00:00+08:00',updated_time text DEFAULT '',last_signin_time text DEFAULT '',
 last_signin_ip text,is_online boolean DEFAULT false, PRIMARY KEY(owner,name));
INSERT INTO privchat_users(user_id,username,display_name,qr_key,user_type) VALUES
 (1,'system','Old System','system-key',1),(101,'alice','Old Alice','alice-key',0);
UPDATE privchat_users SET phone='+8613800000000',email='old-alice@example.com' WHERE user_id=101;
INSERT INTO privchat_devices(user_id) VALUES (101);
INSERT INTO privchat_refresh_tokens(user_id) VALUES (101);
INSERT INTO messages VALUES(1,101,1);
INSERT INTO casdoor."user"(owner,name,id,password,display_name,avatar) VALUES
 ('org','system','system-sub','NEVER-READ','System','system.png'),
 ('org','alice','alice-sub','NEVER-READ','Casdoor Alice','alice.png'),
 ('other','alice','other-alice-sub','NEVER-READ','Other Alice','other.png');
`;
const mapping = [{user_id:1,owner:'org',name:'system'}, {user_id:101,owner:'org',name:'alice'}];
async function setup() { const db = await database(); await db.exec(fixture); await db.exec(migration); return db; }
async function cutover(db,map=mapping) {
 await db.query(`CALL public.privchat_merge_casdoor_users('casdoor."user"'::regclass,$1::jsonb)`,[JSON.stringify(map)]);
 await db.exec('SET search_path=casdoor,public');
}
async function row(db,sql) {return (await db.query(sql)).rows[0];}
const db=await setup();
try {
 await assert.rejects(cutover(db,mapping.slice(0,1)),/exactly all old users/);
 assert.equal((await row(db,"SELECT relkind FROM pg_class WHERE oid='public.privchat_users'::regclass")).relkind,'r');
 await assert.rejects(cutover(db,[mapping[0],{...mapping[1],name:'missing'}]),/Missing Casdoor account/);
 await cutover(db);
 assert.equal((await row(db,"SELECT to_regclass('public.privchat_users') AS old")).old,null);
 assert.equal((await row(db,"SELECT to_regclass('public.privchat_users_user_id_seq') AS old")).old,null);
 assert.equal((await row(db,`SELECT relkind FROM pg_class WHERE oid='casdoor."user"'::regclass`)).relkind,'r');
 let alice=await row(db,`SELECT user_id,name,avatar,email,phone,created_time,updated_time,last_signin_time,qr_key,sync_version,is_forbidden,is_deleted FROM "user" WHERE user_id=101`);
 assert.equal(alice.name,'alice'); assert.equal(alice.avatar,'alice.png');
 assert.equal(alice.phone,'+8613800000000'); assert.equal(alice.email,'old-alice@example.com');
 assert.equal(Date.parse(alice.created_time),Date.parse('2026-11-29T00:00:00Z'));
 assert.equal(Date.parse(alice.updated_time),1); assert.equal(alice.last_signin_time,null);
 assert.equal(alice.qr_key,'alice-key');
 await db.exec('SET enable_seqscan=off');
 for(const [query,index] of [
  [`SELECT user_id FROM "user" ORDER BY COALESCE(public.privchat_casdoor_millis(created_time),0) DESC LIMIT 10`,'ix_casdoor_im_created'],
  [`SELECT user_id FROM "user" WHERE lower(NULLIF(email,''))=lower('alice@example.com')`,'ix_casdoor_im_email'],
  [`SELECT user_id FROM "user" WHERE NULLIF(phone,'')='+8613800000000'`,'ix_casdoor_im_phone']]) {
  const plan=await db.query('EXPLAIN(FORMAT JSON) '+query);
  assert.ok(JSON.stringify(plan.rows).includes(index),'native query must use '+index);
 }
 await db.exec('RESET enable_seqscan');
 await assert.rejects(db.query("SELECT public.privchat_casdoor_millis('2026-11-29 00:00:00')"),/RFC3339/);
 assert.equal((await row(db,'SELECT session_state FROM privchat_devices')).session_state,3);
 assert.ok((await row(db,'SELECT revoked_at FROM privchat_refresh_tokens')).revoked_at);
 assert.equal((await row(db,'SELECT * FROM messages')).user_id,101);
 assert.equal((await row(db,`SELECT count(*)::int AS n FROM pg_constraint WHERE contype='f' AND confrelid='casdoor."user"'::regclass`)).n,3);
 await db.exec(`INSERT INTO "user"(owner,name,id,display_name) VALUES('org','bob','bob-sub','Bob')`);
 const bob=await row(db,`SELECT user_id,qr_key,sync_version FROM "user" WHERE name='bob'`);
 assert.ok(bob.user_id>101);assert.match(bob.qr_key,/^[0-9a-f-]{36}$/);assert.ok(bob.sync_version>0);
 await db.exec(`UPDATE "user" SET display_name='New Alice',avatar='new.png',privacy_settings='{"allow_search":false}',updated_time='2026-11-29T00:00:00.123Z' WHERE user_id=101`);
 const stored=await row(db,`SELECT display_name,avatar,privacy_settings,updated_time,password,sync_version FROM "user" WHERE owner='org' AND name='alice'`);
 assert.equal(stored.display_name,'New Alice');assert.equal(stored.avatar,'new.png');assert.equal(stored.privacy_settings.allow_search,false);
 assert.equal(stored.password,'NEVER-READ');assert.equal(stored.updated_time,'2026-11-29T00:00:00.123Z');assert.ok(stored.sync_version>alice.sync_version);
 await db.exec(`UPDATE "user" SET last_signin_time='2026-11-29T00:00:01Z' WHERE user_id=101`);
 assert.equal((await row(db,`SELECT sync_version FROM "user" WHERE user_id=101`)).sync_version,stored.sync_version);
 await db.exec(`UPDATE "user" SET name='renamed' WHERE user_id=101`);
 assert.equal((await row(db,`SELECT name FROM "user" WHERE user_id=101`)).name,'renamed');
 await assert.rejects(db.exec(`UPDATE "user" SET user_id=999 WHERE user_id=101`),/immutable/);
 for(const column of ['username','avatar_url','status','created_at','updated_at','last_active_at','password_hash']) {
  await assert.rejects(db.query('SELECT '+column+' FROM "user"'),/does not exist/);
 }
 await db.exec(`UPDATE privchat_devices SET session_state=0;UPDATE privchat_refresh_tokens SET revoked_at=NULL;
 UPDATE "user" SET is_forbidden=true WHERE user_id=101`);
 assert.equal((await row(db,`SELECT is_forbidden FROM "user" WHERE user_id=101`)).is_forbidden,true);
 assert.equal((await row(db,'SELECT session_state FROM privchat_devices')).session_state,3);
 await db.exec(`UPDATE "user" SET is_deleted=true WHERE user_id=101`);
 assert.equal((await row(db,`SELECT is_deleted FROM "user" WHERE user_id=101`)).is_deleted,true);
 await db.exec(`UPDATE "user" SET is_forbidden=false,is_deleted=false WHERE user_id=101`);
 assert.equal((await row(db,'SELECT session_state FROM privchat_devices')).session_state,3);
 await assert.rejects(cutover(db),/already applied/);
 console.log('PASS: only physical Casdoor user remains; native fields, missing legacy columns, rollback, IDs, indexes, UUIDs, sync and revocation');
} finally {await db.close();}
const full=await database();
try {
 const dir=new URL('../migrations/',import.meta.url);
 for(const name of (await readdir(dir)).filter(n=>n.endsWith('.sql')&&!n.startsWith('000')).sort()) {
  await full.exec(await readFile(new URL(name,dir),'utf8'));await full.exec('SET search_path=public');
 }
 await full.exec('CREATE SCHEMA casdoor');
 await full.exec(fixture.match(/CREATE TABLE casdoor\."user"[\s\S]*?PRIMARY KEY\(owner,name\)\);/)[0].replace('email text','email varchar(100)').replace('display_name text','display_name varchar(100)'));
 await full.exec(`INSERT INTO privchat_users(user_id,username,qr_key,user_type) VALUES(1,'system','system-key',1),(101,'alice','alice-key',0);
 INSERT INTO casdoor."user"(owner,name,id,display_name) VALUES('org','system','system-sub','System'),('org','alice','alice-sub','Alice');`);
 await full.exec("UPDATE public.privchat_users SET email=repeat('a',130)||'@example.com',display_name=repeat('名',120) WHERE user_id=101; UPDATE casdoor.\"user\" SET email='',display_name='' WHERE name='alice'");
 const before=(await row(full,"SELECT count(*)::int AS n FROM pg_constraint WHERE contype='f' AND confrelid='privchat_users'::regclass AND conparentid=0")).n;
 await cutover(full);
 const after=(await row(full,`SELECT count(*)::int AS n FROM pg_constraint WHERE contype='f' AND confrelid='casdoor."user"'::regclass AND conparentid=0`)).n;
 assert.equal(after,before);assert.ok(after>=20);
 const preserved=await row(full,`SELECT email,display_name FROM \"user\" WHERE user_id=101`);
 assert.equal(preserved.email.length,142);assert.equal(preserved.display_name.length,120);
 assert.equal((await row(full,"SELECT to_regclass('public.privchat_users') AS old")).old,null);
 await full.exec(`INSERT INTO "user"(owner,name,id) VALUES('org','next','next-sub')`);
 assert.ok((await row(full,`SELECT user_id FROM "user" WHERE name='next'`)).user_id>=100000000);
 console.log('PASS: complete production cutover, no compatibility table/view, '+after+' user FKs and sequence high-water retained');
} finally {await full.close();}
