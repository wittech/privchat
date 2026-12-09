// Isolated SQL regression test. Install @electric-sql/pglite in a temporary
// directory and pass that module directory as argv[2]. No external DB is touched.
// Uses production migrations and queries, not a reimplementation of the SQL.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { PGlite } = require(path.resolve(process.argv[2], '@electric-sql/pglite'));
const root = path.resolve(__dirname, '..');

async function main() {
    const db = new PGlite();
    try {
        for (const file of fs.readdirSync(path.join(root, 'migrations')).sort()) {
            if (/^\d+.*\.sql$/.test(file) && !file.startsWith('000_')) {
                await db.exec(fs.readFileSync(path.join(root, 'migrations', file), 'utf8'));
            }
        }
        await db.exec('SET search_path = public; CALL privchat_enable_split_directory();');
        const source = fs.readFileSync(path.join(root, 'src/service/channel_service.rs'), 'utf8');
        const previewSql = source.match(/const CHANNEL_MESSAGE_PREVIEWS_SQL: &str = r#"([\s\S]*?)"#;/)[1];
        const syncSource = source.slice(source.indexOf('pub async fn sync_entities_page_for_channels('));
        const pageSql = syncSource.match(/r#"([\s\S]*?)"#/)[1];
        const preview = async (body, kind, recalled = false) =>
            (await db.query('SELECT privchat_message_preview($1, $2::smallint, $3) AS value', [body, kind, recalled])).rows[0].value;
        const cases = [
            ['你好\n世界', 0, '你好 世界'],
            ['通知正文', 5, '通知正文'],
            ['{"content":"通知\\n正文","metadata":{"secret":true}}', 5, '通知 正文'],
            ['', 0, ''],
            ['{"type":"system.friend_request","content":"secret"}', 5, null],
            ['{"event":"read","content":"secret"}', 5, null],
            ['{"metadata":{"secret":true}}', 5, null],
            ['[1,2,3]', 5, null],
            ['{}', 99, '[自定义消息]'],
            ['{"content":"自定义正文"}', 99, '自定义正文'],
            ['普通自定义文本', 99, '普通自定义文本'],
            ['{}', 1, '[语音]'], ['{}', 2, '[图片]'],
            ['{}', 3, '[视频]'], ['{}', 4, '[文件]'],
        ];
        for (const [body, kind, expected] of cases) assert.equal(await preview(body, kind), expected);
        assert.equal(await preview('不能泄露', 2, true), '消息已撤回');
        assert.equal(await preview('{"event":"read"}', 5, true), null);
        assert.equal(await preview('1e999999999', 0), '1e999999999');
        await db.exec(`
            INSERT INTO "user" (user_id, owner, id, name) VALUES
              (1,'test','1','owner'), (2,'test','2','peer'), (3,'test','3','stranger');
            INSERT INTO privchat_channels (channel_id, channel_type, direct_user1_id, direct_user2_id)
              VALUES (10,0,1,2);
            INSERT INTO privchat_user_channels (user_id,channel_id) VALUES (1,10),(3,10);
        `);
        const read = async (ids = [10], user = 1) => (await db.query(previewSql, [ids, user])).rows;
        const version = async () => (await db.query('SELECT sync_version FROM privchat_channels WHERE channel_id=10')).rows[0].sync_version;
        const insert = async (id, pts, body, kind = 0, channel = 10) => db.query(`
            INSERT INTO privchat_messages (message_id,channel_id,sender_id,pts,content,message_type,created_at)
            VALUES ($1,$2,2,$3::bigint,$4,$5,1700000000000+$3::bigint*1000)`, [id, channel, pts, body, kind]);
        assert.deepEqual(await read(), []);
        const before = await version();
        await insert(101, 1, '第一条');
        await insert(102, 2, '{"content":"系统通知"}', 5);
        await insert(103, 3, '{"event":"read"}', 5);
        assert.deepEqual(await read(), [{ channel_id: 10, content: '系统通知', created_at: 1700000002000 }]);
        assert.deepEqual(await read([10], 3), []); // stale list row != membership
        assert.equal((await db.query(pageSql, [1, before, null, 101])).rows.length, 1);
        let previous = await version();
        await db.exec('UPDATE privchat_messages SET revoked=true WHERE message_id=102');
        assert.ok(await version() > previous);
        assert.equal((await read())[0].content, '消息已撤回');
        previous = await version();
        await db.exec('UPDATE privchat_messages SET deleted=true WHERE message_id=102');
        assert.ok(await version() > previous);
        assert.deepEqual(await read(), [{ channel_id: 10, content: '第一条', created_at: 1700000001000 }]);
        // A bad legacy pointer cannot select another conversation's body/time.
        await db.exec('UPDATE privchat_channels SET last_message_id=999, last_message_at=999 WHERE channel_id=10');
        assert.equal((await read())[0].created_at, 1700000001000);
        previous = await version();
        await db.exec("BEGIN; UPDATE privchat_messages SET content='rolled back' WHERE message_id=101; ROLLBACK;");
        assert.equal(await version(), previous);
        assert.equal((await read())[0].content, '第一条');
        await db.exec("UPDATE privchat_messages SET metadata='{}' WHERE message_id=101");
        assert.equal(await version(), previous); // metadata-only writes do not invalidate
        await db.exec('DELETE FROM privchat_messages WHERE message_id=101');
        assert.ok(await version() > previous);
        assert.deepEqual(await read(), []);

        // Group membership and batch isolation.
        await db.exec(`
            INSERT INTO privchat_groups (group_id,owner_id,name,qr_key) VALUES (20,1,'group','preview-group');
            INSERT INTO privchat_channels (channel_id,channel_type,group_id) VALUES (20,1,20);
            INSERT INTO privchat_channel_participants (channel_id,user_id) VALUES (20,1);
        `);
        await insert(201, 1, '群消息', 0, 20);
        assert.equal((await read([10,20])).length, 1);
        assert.equal((await read([20]))[0].content, '群消息');
        await db.exec('UPDATE privchat_channel_participants SET left_at=1 WHERE channel_id=20 AND user_id=1');
        assert.deepEqual(await read([20]), []);

        // >100 conversations, including equal effective versions. Cursor mode
        // keeps the original since_version and advances scope=cursor:last_id.
        await db.exec(`
            INSERT INTO "user" (user_id,owner,id,name)
              SELECT n,'test',n::text,n::text FROM generate_series(100,204) n;
            INSERT INTO privchat_channels (channel_id,channel_type,direct_user1_id,direct_user2_id)
              SELECT n,0,1,n FROM generate_series(100,204) n;
            INSERT INTO privchat_user_channels (user_id,channel_id)
              SELECT 1,n FROM generate_series(100,204) n;
            ALTER TABLE privchat_channels DISABLE TRIGGER privchat_channels_sync_version_trigger;
            ALTER TABLE privchat_user_channels DISABLE TRIGGER privchat_user_channels_sync_version_trigger;
            UPDATE privchat_channels SET sync_version=100000 WHERE channel_id>=100;
            UPDATE privchat_user_channels SET sync_version=100000 WHERE channel_id>=100;
            ALTER TABLE privchat_channels ENABLE TRIGGER privchat_channels_sync_version_trigger;
            ALTER TABLE privchat_user_channels ENABLE TRIGGER privchat_user_channels_sync_version_trigger;
        `);
        const seen = [];
        let after = null;
        while (true) {
            const rows = (await db.query(pageSql, [1, 0, after, 101])).rows;
            const page = rows.slice(0, 100);
            seen.push(...page.map(row => row.channel_id));
            if (rows.length <= 100) break;
            after = page.at(-1).channel_id;
        }
        assert.equal(seen.length, 106);
        assert.equal(new Set(seen).size, 106);
        // The partial index must support the top-1 plan even with technical
        // events excluded. Disable seqscan only for this index-availability check;
        // this is not a claim about production latency or planner cost estimates.
        await db.exec('SET enable_seqscan = off');
        const plan = await db.query('EXPLAIN (FORMAT JSON) ' + previewSql, [[10,20], 1]);
        assert.match(JSON.stringify(plan.rows), /idx_privchat_messages_preview|channel_id_pts_message_id_idx/);
        console.log('PASS: migrations, summary rules, visibility, lifecycle, rollback, incremental SQL, 106-channel cursor pagination');
    } finally {
        await db.close();
    }
}
main().catch(error => { console.error(error.message); process.exitCode = 1; });
