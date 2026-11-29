# Casdoor user 完全取代旧用户表

切换后的唯一物理用户表是 Casdoor 的 `user`。**不保留 `privchat_users` 表、视图、别名视图或
INSTEAD OF 触发器**。此前兼容视图方案已经移除。

## 代码和数据模型

所有运行期 SQL 直接访问物理 `"user"`：用户仓库、群成员、消息发送人、频道列表、隐私、
二维码、助理、呼叫推送、设备鉴权和 token 状态检查均已调整。
Rust 用户对象使用 `user_id`、`owner`、Casdoor 字符串 `id`、`name`、`avatar`、
`is_forbidden`、`is_deleted`、`created_time`、`updated_time`、`last_signin_time` 等原生字段。
数字 `user_id` 与 Casdoor 字符串 `id` 是不同身份字段，聊天外键始终使用前者。

| Casdoor 存储字段 | 实现 |
| --- | --- |
| user_id | 新增 bigint，全局唯一，自增序列 `public.casdoor_user_id_seq`；原 ID 保留且不可修改 |
| name / phone / email / display_name / avatar | 使用 Casdoor 原列，不新增 username/avatar_url 副本 |
| password / password_type / password_salt | 仅由 Casdoor 管理；IM 不读取、不验证、不保存密码 |
| user_type | 新增 smallint：0 普通用户、1 系统、2 Bot、3 私人助理 |
| is_forbidden / is_deleted | 原生布尔状态；仅在 IM 响应适配中映射 2/3，其余为 0；没有 status 列 |
| privacy_settings | 新增 jsonb |
| created_time / updated_time / last_signin_time | 原生 RFC3339 字符串；Rust 仓库校验并解析时区，写入时生成 RFC3339 |
| sync_version | 新增 bigint，沿用 `privchat_user_entity_sync_version_seq`，原生表触发器推进 |
| business_system_id | 新增 varchar(64) |
| qr_key | 新增 varchar(64)，默认 UUID，用户旋转也使用 UUID；旧二维码保留 |

Casdoor Go `User` 已补齐六个扩展字段，使用 XORM 只读映射，避免旧 API 全字段更新归零。
缺少的数据库默认值、唯一约束和变更触发器由迁移补齐；既有 owner/name 复合主键不变。
原生 `email` 扩为 varchar(255)，`display_name` 扩为 varchar(128)，避免旧 IM 资料被截断。
迁移只扩容较短的列，不缩小既有更宽列或 text。

客户端协议和缓存资料对象的 username/avatar_url/毫秒时间/status 键只属于响应转换，
不对应数据库兼容列。实际 SQL 不再查询这些旧用户列。密码模块、本地密码注册/登录/refresh
以及未接入真实认证的示例 AuthService 均已移除。用户创建/改名交给 Casdoor；
本人昵称/头像以及隐私更新直接写同一物理 user 表。

## 表定位配置

Casdoor 与 IM 必须位于同一个 PostgreSQL database。物理表名为 user，schema 可配：

```toml
[account]
mode = "PLATFORM"
user_table = "public.user" # Casdoor 位于独立 schema 时改为 casdoor.user
```

连接池对每条新连接设置受校验的 `search_path=<Casdoor schema>,public`，所以 `"user"`
直接解析到配置的物理表。启动会核验它是物理表、解析目标一致、设备外键直接引用该表，
并检查原生列及扩展字段。不会自动创建影子用户表或兼容视图。
当前要求 Casdoor 使用无表名前缀的 user 表；非 user 的目标配置会明确拒绝。

OIDC 模式下，`[account.oidc].user_table` 是有效目标；PLATFORM 模式使用 `[account].user_table`。
BUILTIN 仅保留为旧配置兼容值，不能重新开启本地密码认证。默认模式已改为 PLATFORM。

## 数据迁移

尚未连接或修改实际业务数据库。历史 001 至 005 只作为升级输入保留，不改写发布基线。
006 安装显式迁移过程；它不会在没有身份映射时擅自合并员工账号。

1. 在 Casdoor 初始化其完整 user 表，并通过 Casdoor 创建/确认原 IM 用户对应账号。
   包括系统号、Bot 和助理；系统通知账号保留数字 ID 1。非普通账号不开放交互登录。
2. 审核全部旧 user_id 到 Casdoor owner/name 的一对一映射；禁止仅凭邮箱/手机号自动合并。
   例如 `identity-map.json`：

   ```json
   [{"user_id":1,"owner":"example-org","name":"system"},
    {"user_id":100000001,"owner":"example-org","name":"alice"}]
   ```

3. 完成备份与恢复演练，停止两边写入，用新 PrivChat binary 执行 `privchat migrate`。
4. 使用有 DDL 权限的迁移账号执行：

   ```sh
   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -v map="$(cat identity-map.json)" <<'SQL'
   BEGIN;
   SET LOCAL lock_timeout = '10s';
   CALL public.privchat_merge_casdoor_users('casdoor."user"'::regclass, :'map'::jsonb);
   COMMIT;
   SQL
   ```

   新装数据库的旧用户为空时，映射可以使用 `[]`。迁移核验完整覆盖和唯一身份后，
   将六个 IM 扩展并入 Casdoor，原生资料仅在目标为空时回填，不迁移密码。
   保留数字 ID 和序列高水位，重建原用户外键的目标（包括分区父约束），随后真正删除
   旧用户表及其旧 ID 序列。**不创建替代视图**。未知依赖或冲突中止整个事务，不使用 CASCADE。
   新 Casdoor 账号 ID 若与旧 ID 冲突，必须先人工修正映射/分配顺序，不能重写聊天历史。
5. 验收 `SELECT to_regclass('public.privchat_users')` 为 NULL、全部原用户外键指向 Casdoor user。
   配置运行账号对 native user 必要列的 SELECT/UPDATE、序列 USAGE 以及原 IM 业务权限。
   Casdoor 组织使用软删除，存在聊天历史的账号保留墓碑。
6. 按配置启动两边，验证登录、续期、封禁、资料、隐私、二维码、好友同步和历史消息。

原 IM 密码不复制到 Casdoor；需要用户在 Casdoor 完成凭证注册/重置。
新组织默认密码算法为 pbkdf2-sm3，已有密码不能仅修改算法标签。
已合表的数据库不能直接回滚旧 binary；恢复方案必须保全切换后的聊天写入。
如果曾在其他环境执行旧兼容视图版 006，应先按其迁移账本做专门升级，不能绕过摘要校验。
本工作区的旧实现未部署到业务数据库。

## OIDC 和设备令牌

按 config.example.toml 配置 mode=OIDC、issuer、client_id、组织、user_table、证书路径和
client secret 环境变量。SDK 固定到官方提交 b93793423a5cd66c2fb90592ac965c72e715fa23。
除 loopback 外要求 HTTPS；验证并发有界，HTTP 连接/总超时为 3/10 秒。

应用后端负责 OAuth 授权码、state、nonce、PKCE 与回调验证；完成后持 service key 调用
`POST /api/service/auth/oidc/exchange`，提交 Casdoor access_token、UUID v4 device_id 和 device_info。
IM 校验 RS256 签名、issuer/audience/azp、tokenType=access-token、scope 和有效期，
在线 introspect，再通过当前物理 user 的 owner/id 解析 user_id 和原生状态。
不接受 ID/refresh token、opaque token 或缺少必要信任字段的自定义 token。

返回现有 IM access/refresh 与设备版本，消息和文件继续使用 IM token。
OIDC 下旧按 UID 签发入口关闭；refresh 仍走 service-only `/api/service/auth/refresh`。
封禁、删除、外部身份及密码变更在原生表事务内撤销设备和 refresh；解禁不复活旧凭证。
IM 解封只清 is_forbidden，不清 is_deleted。
外部 OAuth logout/revoke 阻止再次换票；应用仍需联动撤销独立 IM 会话。
证书通过配置与滚动重启轮换，当前未实现自动 JWKS 更新。

## 缓存和容量

原生 user 表触发器在提交后通知各 IM 节点清理 L1/Redis 用户资料；不依赖视图触发器。
last_signin/online/纯更新时间不制造资料版本风暴。隐私授权直接读 native JSONB。
所有认证模式均启动目录监听，连接池至少 2 条，其中一条用于监听。
目录监听中断时拒绝授权并清认证绑定，恢复后重新认证；展示缓存仍有 TTL 和并发失效边界。
所有用户 JOIN 使用 name/avatar/原生状态；邮箱、手机号、创建时间和同步游标有匹配索引。

SessionManager 使用分片 DashMap；部分统计、清理和用户会话列举仍是全量扫描。
尚无百万并发容量证据，也未执行真实 Casdoor 客户端联调或 Redis 双节点失效演练。
必须在目标环境区分在线连接、请求率、消息扇出进行阶梯压测，记录 P99、内存、池等待、
数据库锁和 outbox 积压，不能把源码检查和功能回归当作容量承诺。

## 回归

scripts/test_casdoor_cutover.mjs 可在 PGlite 或专用 PostgreSQL 运行：检查旧表/视图不存在、
旧用户列不存在、原生字段读写、长资料保留、自增/UUID、索引、同步版本、撤销与 22 个外键。
tests/casdoor_directory_db_test.rs 直接用物理 user 验证仓库、状态和设备令牌；
其他业务测试夹具也改为 Casdoor 原生列。
