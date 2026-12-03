# Casdoor 身份接入与数据库拆分

## 独立数据库模式

设置 `[account.directory]` 后，PrivChat 使用两个独立连接池：

- `DATABASE_URL` → `privchat`：聊天业务、设备、IM 令牌、数字身份和 IM 元数据。
- `CASDOOR_DATABASE_URL` → `casdoor`：Casdoor 原生用户资料、账号状态和凭证。

Casdoor 身份使用 `(owner, id)`，其中 `id` 是原生字符串字段；**不要求、不新增 Casdoor
用户表的 `user_id`、`user_type`、`privacy_settings`、`sync_version`、`business_system_id` 或 `qr_key`**。
现有本地 Casdoor 源码曾加入的扩展字段即使存在也不会被此模式读取或写入，不需要改 Casdoor Go 代码。

PrivChat 中的 `public."user"` 是本地 IM 身份表及资料投影，不是 Casdoor 的账号表：
`user_id` 是数字聊天 ID，`owner/id` 是稳定映射，隐私、二维码、类型和同步版本归 IM 所有。
其余姓名、头像、联系方式、状态等字段是可重建投影，不存储密码或密码摘要。
22 个业务外键只引用本地表，消息/群组/会话列表的 JOIN 不跨库。

用户仓库的查询从 Casdoor 刷新相关资料，再组合本地 IM 字段；昵称/头像及管理接口的资料、
状态变更写入 Casdoor，禁止通过旧全对象 `update` 回放过时的封禁状态。账号创建和改名仍由 Casdoor 完成。
业务列表显示投影，由下面的持久事件刷新，存在同步延迟；并非每条消息都访问 Casdoor。
管理端分页、搜索和计数直接在 Casdoor 组织范围内查询，分页只刷新当前页的本地资料投影。IM 用户类型仍由业务库管理，未映射的 Casdoor 账号默认为普通用户。显式全目录查询采用每批 200 条的游标遍历。

### 新建空库的配置与初始化

```dotenv
DATABASE_URL=postgres://<user>:<password>@<host>:<port>/privchat
CASDOOR_DATABASE_URL=postgres://<user>:<password>@<host>:<port>/casdoor
```

```toml
[account]
mode = "PLATFORM" # 要由 IM 校验 Casdoor access token 时改为 OIDC，并填写 account.oidc
user_table = "public.user" # 远端 Casdoor 库中的表

[account.directory]
database_url_env = "CASDOOR_DATABASE_URL"
organization = "你的 Casdoor organization" # 原生 user.owner；必须与 OIDC organization 一致
```

1. 将 Casdoor 自身的 `driverName` 配置为 `postgres`，连接 `casdoor` 库，并通过 Casdoor
   初始化完整的原生用户表。不要把测试用的精简 user 表作为生产初始化脚本。
   本地 Casdoor 支持环境变量 `driverName=postgres`、`dataSourceName=<Casdoor PostgreSQL URL>`、
   `dbName=casdoor` 覆盖 app.conf，因此不必把连接密码写进该仓库。
   这台翰高实例没有 `postgres` 维护库，且目标库已手动创建，启动 Casdoor 时使用默认的
   `-createDatabase=false`，避免其旧建库逻辑尝试连接 `postgres`。
2. 对 `privchat` 库运行重建后的 `privchat migrate`，安装 `001`～`007`。然后显式执行：

   ```sql
   CALL public.privchat_enable_split_directory();
   ```

   此过程只支持旧 `privchat_users` 为空且尚无本地 `user` 的新库；有历史用户或已合表的库会拒绝，
   必须另行审核迁移映射，不能用此过程重编号现有身份。`006` 的旧合表过程不再需要调用。
3. 在 `casdoor` 库执行 `integrations/casdoor/001_directory_outbox.sql`，然后：

   ```sql
   CALL privchat_integration.install_directory('public."user"'::regclass);
   ```

   此步骤在独立 schema 安装事件表和原生 user 表变更触发器，并给现有用户建立初始事件。
   同时为非空的 `(owner,id)` 安装唯一索引；已有重复身份会使安装失败，不会自动合并用户。
   运行账号需要原生用户资料的 SELECT/必要 UPDATE，以及事件表 SELECT/DELETE；不需要读取密码列。
   Casdoor 写入账号需要事件表 INSERT 及 integration schema 的 USAGE。
4. 系统号/Bot/助手必须预先按真实 Casdoor `owner/id` 绑定 IM 数字身份及 `user_type`；
   开启系统消息时系统号保留 `user_id=1`。不要按邮箱或姓名自动合并已有身份。
   空库可在第一次启动同步前显式插入本地映射，例如（替换为真实 Casdoor 身份）：

   ```sql
   INSERT INTO public."user"(user_id,owner,id,name,user_type)
   VALUES(1,'your-org','actual-casdoor-system-id','system',1);
   ```

5. 启动 PrivChat；启动校验两库结构及捕获触发器，并重放积压事件。启用 OIDC 时还需证书、
   应用配置和 service key，换票接口仍为 `/api/service/auth/oidc/exchange`。

### 跨库状态同步

Casdoor 用户表事务内写 `privchat_integration.directory_events`，仅保存身份和是否撤销会话的标记，
不复制密码。PrivChat 每秒取最多 100 个事件，先在业务库原子提交投影、撤销和幂等 inbox，
再确认远端事件。中断后重放不会重复执行同一事件；不使用可能漏掉晚提交事务的序列高水位。
封禁后立即解禁也会保留撤销事件，旧设备和 refresh token 不复活；硬删除保留本地身份墓碑。

业务库原有 LISTEN/NOTIFY 通知所有 IM 节点清缓存和关闭会话。外部同步失败/30 秒超时后清理会话并
拒绝会话授权，恢复并清空积压后要求重新认证。外部同步状态与本地监听状态分别控制，不能互相覆盖。
跨库状态同步不是分布式事务，存在轮询、处理和网络超时延迟；授权时还会读取远端当前用户状态。
当前事件安装对应一个 PrivChat 业务库，可部署多个 IM 节点；多个独立业务库需要各自的消费队列。
业务库 `privchat_directory_inbox` 在跨库提交期间保留幂等记录；远端事件删除成功提交后，自动清理本批记录。清理失败只记录警告，残留记录可后续维护；不可在远端事件仍可能重放时清除。

### 验证

`scripts/test_split_directory.mjs` 在指定维护库的实例上创建两个一次性数据库，验证独立原生表、
身份映射、22 个外键、资料更新、隐私保留、封禁/解禁、密码变更、事件重放和硬删除。
设置 `PRIVCHAT_TEST_DATABASE_URL`（翰高可指向 `/highgo`）和可选 `PG_MODULE` 后运行。
`cargo test --test split_directory_db_test` 验证实际 SQLx、用户仓库和跨库事件消费者。
需要先准备项目 SQLx 编译期查询所需的数据库及 Rust 构建环境；Node SQL 回归不能代替 Rust 构建。

## 旧共库模式（未配置 account.directory 时）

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

下列步骤说明旧共享库的显式迁移。拆库部署使用本文前面的 007 初始化流程。
本地翰高实例的两个库已完成结构初始化，结果见 `reports/2026-12-01-highgo-initialization.json`；没有导入用户或组织数据。历史 001 至 005 只作为升级输入保留，不改写发布基线。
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
