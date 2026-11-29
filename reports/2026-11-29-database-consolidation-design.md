# Casdoor 与企业 IM 数据库合并设计

日期：2026 年 11 月 29 日。目标：**一个 PostgreSQL 数据库，组织和员工主资料只维护一份，IM 保留必要的业务扩展与历史关联**。

建议将 Casdoor 与 PrivChat 放在同一个 PostgreSQL database 内，用 schema 区分表归属。Casdoor 管理人员和组织主数据，IM 读取受控的主资料视图；现有 `privchat_users` 逐步收窄为聊天主体和 IM 专属字段，继续保留原数字 ID。

这是对[原集成分析](2026-11-29-im-casdoor-design-analysis.md)中资料投影方案的进一步收敛：共库后，不再以长期保存一套完整员工及部门副本为最终目标。本文是设计分析，未连接或迁移实际数据库，未修改程序和配置。源码基线仍为 PrivChat `6515c27`、Casdoor `4df245f6`。

## 一 推荐的最终布局

```text
一个 PostgreSQL database，例如沿用现有 privchat 库
│
├── casdoor schema
│   ├── user                  员工账号及唯一人员主资料
│   ├── organization          企业组织主资料
│   ├── group                 部门或身份分组
│   ├── application           OAuth 应用
│   ├── token / session       Casdoor 认证状态
│   ├── cert / provider       证书及认证提供方
│   └── 其他 Casdoor 自有表
│
├── public schema
│   ├── privchat_users        IM 主体 ID 及业务扩展
│   ├── privchat_friendships  好友及联系人备注
│   ├── privchat_channels     会话
│   ├── privchat_messages     消息及其分区
│   ├── privchat_devices      IM 设备状态
│   ├── 其他 privchat_*       群 文件 已读 同步 投递
│   └── privchat_migrations   IM 迁移账本
│
└── integration schema
    ├── identity_links        Casdoor 身份到 IM 数字 ID 的关联
    ├── tenant_bindings       外部组织到 IM 租户策略的关联
    ├── directory_*_view      经筛选的人员和组织查询视图
    └── identity_change_outbox 主资料变化事件与处理状态
```

上图的 `user` 等名称以无表前缀为示例；部署使用 `tableNamePrefix` 时必须保留实际前缀，不能据此直接重命名现有表。`integration` 中的对象属于自建集成契约，不让 Casdoor 的 ORM 把它们当作自身模型管理。

这是一套数据库里的不同命名空间，不是三个数据库。PostgreSQL 支持同库跨 schema 查询及权限控制；schema 本身不自动构成访问隔离，必须配合数据库角色授权。[PostgreSQL schema 文档](https://www.postgresql.org/docs/16/ddl-schemas.html)

不要求本次合并同时升级 PostgreSQL 大版本。选择与两边实际版本、扩展及备份工具验证兼容的版本；PrivChat 当前依赖 PostgreSQL，Casdoor 源码支持 PostgreSQL，因此以 PostgreSQL 为共同目标比把 IM 改成 MySQL 改动更小。

## 二 三种合并程度的比较

| 选择 | 数据布局 | 重复资料 | 改造成本 | 判断 |
| --- | --- | --- | --- | --- |
| 只合部署 | 同一 database，保留两份完整人员资料 | 仍存在 | 较低 | 适合作为迁移中间态 |
| 主数据一份加 IM 扩展 | Casdoor 存主资料，IM 留 ID 和专属字段，通过视图或查询关联 | 人员和组织主资料不重复，允许缓存 | 中等 | 推荐最终形态 |
| 全部塞入一张用户表 | Casdoor 和 IM 都修改同一张大表 | 表面上最少 | 高 | ID、字段、生命周期和升级冲突明显，不推荐 |

用户表有两张，并不一定代表人员被重复维护。一个员工拥有一条 Casdoor 主记录和一条 IM 扩展记录，是不同职责的一对一关联。只有姓名、邮箱、头像等同一业务事实被两边独立修改时，才会形成两个数据来源。

## 三 源码支持情况与限制

### Casdoor 可以放入独立 schema

[ormer.go](../../casdoor/object/ormer.go) 的 `setPostgresSchema` 会读取 DSN 的 `search_path` 并调用 `engine.SetSchema`；`InitAdapter` 通过 `tableNamePrefix` 配置表名映射。因此存在实现 `casdoor.*` 独立命名空间的源码基础。

建议配置结构如下，仅用于说明参数关系，不是可直接用于生产的凭证：

```ini
driverName = postgres
dataSourceName = user=casdoor_app password=<secret> host=<db-host> port=5432 dbname=privchat search_path=casdoor sslmode=verify-full
dbName = privchat
```

`<secret>` 由现有秘密管理方式注入，TLS 配置按实际环境补齐。对 PostgreSQL，`ormer.open` 使用完整 `dataSourceName`，不会像 MySQL 一样把 `dbName` 拼到连接串末尾，因此 DSN 内必须显式指向同一个目标 database。

初次迁移建议保持原有表前缀；不把“换数据库、换 schema、换前缀、改数据模型”一次做完。DSN 的 schema 使用固定可信名称 `casdoor`，不把多个逗号分隔名称交给当前简单解析后再传入 `SetSchema`。

Casdoor 的 `createTable` 启动时逐个调用 `Sync2`。`--createDatabase=false` 只跳过创建数据库，不会自动关闭这些结构同步。必须验证它只操作 Casdoor 自有 schema；若希望运行账号完全没有 DDL 权限，还需另外改造启动和升级流程，不能仅修改该参数。

### PrivChat 第一阶段保留 public

[001_baseline.sql](../migrations/001_baseline.sql) 大量显式定义 `public.privchat_*`，包括表、分区、序列、函数和触发器。[migrate.rs](../src/migrate.rs) 的账本位于 `public.privchat_migrations`，执行迁移还会恢复 `search_path TO public`。

因此第一阶段应保留现有 IM 对象在 `public`。仅设置连接 `search_path=im` 不能把现有迁移改到 `im` schema。

若以后确需 `im.*`，应单独处理：迁移器命名空间、全部历史对象、分区、函数体中的名称解析、序列、原生 SQL、SQLx 构建库和测试夹具。PostgreSQL 的 `ALTER TABLE SET SCHEMA` 只解决指定表及其相关部分对象的移动，不能代替整个应用命名空间改造。[ALTER TABLE 文档](https://www.postgresql.org/docs/16/sql-altertable.html)

## 四 人员资料如何去重

### 保留聊天主体 ID

PrivChat 当前使用 `BIGINT user_id`，Casdoor 的数据库主键是 `owner + name`，token 的 `sub` 是字符串 `User.Id`。不能把 Casdoor `user` 直接改名为 `privchat_users`，也不应把所有历史消息发送者改成字符串。

推荐保留 `privchat_users.user_id`，通过 `integration.identity_links` 关联 Casdoor 的稳定 ID，外部用户名只作为定位辅助字段。普通员工通常是一对一；平台号、Bot、私人助理属于 IM 主体，不要求对应 Casdoor 员工。

| 当前 IM 字段 | 最终来源或位置 | 合并处理 |
| --- | --- | --- |
| `user_id` | IM 主体 | 保留，不重写消息和好友外键 |
| 用户名、姓名、头像、邮箱、手机号 | Casdoor User | 普通员工从只读视图读取，迁移稳定后删除 IM 重复列或收窄其用途 |
| `password_hash` | Casdoor 管理员工认证 | 完成账号迁移后清除普通员工的 IM 密码数据 |
| `user_type` | IM 主体类型 | 保留，Casdoor 的 User.Type 不直接替代它 |
| 隐私、二维码、最后活跃、IM 创建时间 | IM | 保留 |
| 账号禁用、删除状态 | Casdoor | 直接读取，并传播撤销事件 |
| IM 禁言、业务封禁、连接撤销代次 | IM | 保留，与 Casdoor 禁用状态共同决定可用性 |
| 客户端资料同步版本 | IM 变更事件 | 保留，不能仅依赖 Casdoor 的更新时间字符串 |

现有 `status` 需要拆清“身份账号停用”和“IM 业务限制”的含义，不能把其中一个当作另一个的副本覆盖。保留必要的禁用缓存可以降低故障时的风险，但它不是第二个允许人工维护的账号状态来源。

`identity_links` 至少保存 `im_user_id`、身份来源、`issuer`、`subject`、外部组织定位及当前 owner/name；对有效的外部身份组合设唯一约束，`im_user_id` 继续外键引用 IM 主体。Casdoor 当前 `User.Id` 仅声明普通索引，不能未经重复值核验和唯一约束就直接作为跨 schema 外键目标。也不建议对 Casdoor 可改名的 owner/name 设置级联删除，让身份删除连带删除聊天历史。

读取层可以新增 `privchat_user_profiles_view`，关联 IM 主体、身份映射和筛选后的 Casdoor 资料。`privchat_users` 仍是实际基础表，不能直接替换成普通视图，否则现有消息等外键无法原样维持。对已停用或删除的员工，需要由 IM 状态和可选历史展示快照提供明确的离职展示，不能因 JOIN 无记录就把其历史消息从查询结果中消失。

平台号和机器人显示名可放独立的 `privchat_local_profiles` 扩展，员工显示名来自 Casdoor。组合资料查询按主体类型选择来源，不让本地姓名覆盖员工的主资料。继续保留必要缓存不违反主数据一份的目标，缓存需有过期和失效机制。

### 使用受控查询契约

建议提供 `integration.directory_users_view` 和 IM 内部资料组合查询，返回 IM 需要的字段。视图只组合或筛选实时数据，不持久化另一套资料；如果使用 materialized view，则它仍是缓存副本，需要另外设计刷新。

[UserRepository](../src/repository/user_repo.rs) 的读取目前直接查 `privchat_users`，群名单也直接取本地显示名。应统一改由资料查询层读取，而对 IM 设置的写入继续写扩展表。不要通过可写兼容视图把 IM 更新悄悄转写到 Casdoor 身份表。

IM 运行角色只获得必要视图的读取权限，不授予整张 Casdoor User 的 SELECT；后者还包含密码、MFA 等敏感字段。视图的执行身份、底层权限和对象 owner 必须配套设计。应用端继续校验 tenant 和资料可见性，普通数据库视图并不会自动识别每个员工的授权范围。

### 身份约束与删除

本地 Casdoor `User.Id` 当前是普通索引，不是声明的唯一主键。关联导入前必须检查非空和唯一性，不直接创建引用该列的外键；若要增加唯一约束，需单独验证所有现有账号及 Casdoor 升级兼容性。

第一版可以在集成层对受信任的 `issuer + subject` 建唯一关联，并校验它实际只对应一个 Casdoor 账号。不要靠相同邮箱自动合并，也不要靠可改名的 `owner + name` 作为不可变聊天身份。

员工删除或离职时保留 IM 主体和历史消息，取消登录与通信资格；不采用从 Casdoor 员工表级联删除全部聊天记录的外键。对已删除人员，历史展示使用明确的离职或已删除占位。若要求保留发送时姓名，可以定义消息审计快照，它表达历史事实，不是当前人员主资料的另一份权威副本。

## 五 组织与部门如何去重

组织名称、部门名称、层级、负责人等继续由 Casdoor 管理，IM 不新增可独立编辑的组织或部门主表。

`integration.tenant_bindings` 只保存本地租户 ID、外部组织关联、IM 策略和状态，不重复保存组织介绍等字段。这样用户、会话、权限仍有稳定的内部租户键；组织改名通过受控重绑定保持原 tenant，而不是产生新组织下的空聊天空间。

部门目录优先通过受控查询或 Casdoor API 读取。可缓存部门列表，不在最终模型里强制保存完整的 `directory_groups` 与 `directory_memberships` 副本。

成员关系需要特别核验：[group.go](../../casdoor/object/group.go) 的部门用户查询依赖 `userEnforcer`，而 [user_enforcer.go](../../casdoor/object/user_enforcer.go) 会加载 Casbin 策略。不能只见 User 存在 `Groups` 字段，就直接假定对该列展开即可完整恢复全部部门成员。

建议第一版保留 Casdoor 的部门成员查询 API，主数据仍只有一份；确需直接 SQL 加速时，先固定 Group 类型、Casbin 模型与实际策略表映射，再定义受控视图并用官方 API 的结果对账。不要在 IM 内另写一套未经验证的 Casbin 关系解释器。

好友、备注、聊天群与群成员继续保留在 IM。部门与聊天群分别表达组织任职和通信空间，两者不合并；部门群可通过来源关联及规则自动维护。

## 六 共库后仍需要变更事件

Casdoor 更新姓名后，资料查询视图可以立即读到新值，但客户端本地数据库和 Redis 不会因此自动刷新。现有 [资料失效逻辑](../src/service/user_profile_invalidation.rs) 依赖 IM 用户的同步版本和通知，所以去掉重复字段时必须补齐跨系统变更桥接。

推荐共库采用以下组合：

1. 对 Casdoor 人员资料及身份状态的受控列变更，增加集成层管理的轻量数据库触发器，在同一数据库事务写 `identity_change_outbox`；只存主体键、变化类型和处理状态等必要信息。
2. worker 读取已提交待处理事件，关联 IM user_id，推进 IM 实体同步版本、清缓存并发送失效提示。事件不要求把整份人员资料重新落到 IM 表。
3. Group 成员等包含业务语义的变更先复用 Casdoor API 与 Webhook，并定期对账。确认实际写入路径后，再决定是否覆盖相应策略表事件。
4. 账号停用在 IM 新请求中校验权威状态，并通过事件主动断开已有连接；只依赖异步事件会存在处理延迟。

这会增加数据库级集成契约，归独立版本化迁移管理。Casdoor 升级前必须回归相关表列和触发器；触发器只做短小的事务内写入，不调用网络或逐个广播用户。

触发器写入专用 schema 的权限需要精确授予。若使用 SECURITY DEFINER 函数，应固定安全的 search_path、限定函数 owner 与执行权限，不借它扩大对身份表的读写能力。

outbox 按待处理状态领任务，可配合行锁领取和重试，不用“最大事件 ID 已处理到哪里”简单跳过旧 ID：数据库序列分配顺序不保证等于事务提交顺序。广播失败允许重试，客户端同步必须能发现版本变化。

不希望维护数据库触发器时，也可以使用 Casdoor Webhook 加定期对账；代价是资料同步存在事件延迟，需验证事件覆盖和失败恢复。共库提供了同事务写事件的条件，但两个服务各自打开的数据库事务不会自动变成一个事务。

## 七 权限和结构升级的归属

| 主体 | 所需权限 | 不应拥有的权限 |
| --- | --- | --- |
| Casdoor 服务角色 | 自有 schema 的正常读写；当前启动 Sync2 所需结构权限 | IM 消息表写入和数据库超级用户权限 |
| IM 服务角色 | IM 业务表读写、受控人员目录视图读取 | 读取密码和 MFA 原始字段、直接修改 Casdoor 人员表 |
| 集成 worker | outbox 处理、身份关联和 IM 版本更新所需权限 | 任意修改认证应用与密钥 |
| 发布迁移角色 | 按组件负责的 DDL | 常驻业务运行身份 |

schema 和表的 owner、默认权限、新增表权限都应纳入初始化；撤销普通角色对 `public` 的不必要 CREATE 权限，显式配置各连接的 search_path。IM 连接保留 `public`，跨 schema 查询使用显式名称，不把 `casdoor` 隐式加入 IM 的任意名称解析路径。

Casdoor 继续管理自己的模型结构，PrivChat 继续执行 `privchat migrate`，集成视图和触发器由单独的集成迁移负责。三者定义升级先后，不共享一个没有组件边界的迁移编号，也不修改已执行过的 IM 基线。

给 IM 授权的人员视图只列明确需要的列，不使用 `SELECT *`，也不直接授予整张 Casdoor user 表的读取权限。密码哈希、MFA 密钥、第三方凭证和其他敏感属性不属于聊天资料。视图提供有限字段，tenant 和通讯录可见性仍需在业务查询中校验，不能认为只读视图自动实现了行级隔离。

同库后登录和消息竞争同一数据库资源。分别设置连接池上限、SQL 超时和后台任务限速，为登录查询保留连接容量；统一备份只解决运维入口，不消除资源竞争和共同故障范围。

## 八 迁移步骤

### 阶段一 盘点与演练

确认实际 Casdoor 引擎、数据库版本、前缀、用户数、表清单、字符集和存量数据；确认 IM migration 账本及核心表大小。源码支持 PostgreSQL，不等于部署已在使用 PostgreSQL。

优先考虑沿用现有 PrivChat database，把通常较小的身份库迁入新增 schema，减少搬动大体量消息分区。先在隔离测试环境完成一次全量演练，记录耗时和冲突，不直接更改现网配置。

### 阶段二 先完成物理共库

| Casdoor 当前来源 | 建议办法 | 需要核验 |
| --- | --- | --- |
| PostgreSQL | 用一致性备份恢复到临时库，整理为目标 schema 后再生成经验证的恢复包 | 表、序列、索引、默认值、函数、前缀、对象 owner 与权限 |
| MySQL 或其他引擎 | 按对应 Casdoor 版本在目标 schema 建结构，再通过受控 ETL 转换和导入全部必要数据 | 字符串大小写规则、空串与 NULL、序列化字段、时间、二进制、密码算法参数 |

`pg_restore --schema` 是对象筛选参数，不是任意 schema 重命名工具；不能认为增加一个参数就能把原 public 对象自动映射到 casdoor。schema 整理在临时库演练，不用全局字符串替换 dump 来处理复杂对象依赖。

Casdoor 数据迁移不只包括 user 和 organization。应用、证书、提供方、权限策略、会话和必要 token 状态也需按实际连续性要求迁移；密码哈希与算法、盐保持原语义，不把哈希再次当密码重算。OIDC 外部地址、client_id、证书和稳定 User.Id 保持契约，数据库地址变化不应顺便改变 issuer。

不要通过指向空库后自动初始化来代替数据迁移。恢复时核验 Casdoor 默认初始化是否会追加或覆盖配置，使用与备份匹配的程序版本。

PostgreSQL 的 dump 能取得单库内部一致快照，但备份后产生的写入需要另外追平；多个源数据库分别备份不代表拥有同一个业务时点。[PostgreSQL 备份文档](https://www.postgresql.org/docs/16/backup-dump.html)

### 阶段三 关联身份并切换读路径

1. 建立旧 `user_id` 到 Casdoor 稳定 ID 的审核清单，处理同名、同邮箱、重复 ID 和缺失组织。
2. 追加映射、受控视图与变更事件迁移，先保持旧资料列，比较新旧查询结果。
3. 改造 UserRepository、群成员资料、搜索、实体同步及缓存，使普通员工资料读取 Casdoor 来源；本地平台号读取自己的资料扩展。
4. 将人员资料编辑统一收敛到 Casdoor。若从 IM UI 发起编辑，应经 Casdoor API 完成其校验，不直接更新身份库。
5. 小范围验证改名、停用、删除、部门调整和离线客户端恢复，再扩大到全部员工。

可以在过渡期保留只用于对账的旧资料副本，但它不得作为新写入口或无条件降级来源。数据来源切换应显式配置，不用“新查询失败就读任意旧状态”的方式掩盖故障。

### 阶段四 切换及清理

企业初期推荐预约维护窗口：暂停相关写入、追平最终差异、备份并核验、修改连接配置、启动固定版本服务、验收，再开放写入。大规模无停机方案需要另外设计 CDC、切换栅栏和去重，本轮不把它当成一次普通配置替换。

稳定观察后，再追加迁移移除 IM 员工重复资料列和旧密码数据；收窄或删除之前为资料副本设计的完整目录表。历史 ID、好友、群、消息、附件引用及迁移账本始终保留。

回滚方案要分清“尚未开放目标库写入”和“已产生新写入”。前者可以回切原库；后者需要补回新增账号、token 状态和聊天数据或执行前向修复，不能只改回连接串并忽略新数据。

数据库统一备份仍需配套对象存储和文件引用恢复方案。只恢复数据库不等于附件对象也回到相同状态。

## 九 验收清单与建议排期边界

| 检查 | 通过标准 |
| --- | --- |
| 数据完整 | 必要表记录数、关键字段抽样或摘要、序列值、权限策略及 ID 关联一致 |
| 登录连续性 | 正常登录、刷新、MFA、SSO、停用、退出和证书轮换行为符合切换策略 |
| 历史完整 | 老 user_id 不变，好友、群、消息和附件引用无孤儿关系 |
| 资料单一来源 | Casdoor 修改后 IM 查询与客户端收敛；IM 无第二个独立编辑入口 |
| 跨组织隔离 | 相同姓名或邮箱不串号；查询视图、服务 API 和客户端 scope 不越权 |
| 类型兼容 | BIGINT、SMALLINT、布尔、NULL、字符串时间和 JSON 等经真实驱动验证 |
| ORM 升级 | Casdoor Sync2 只管理自有 schema；IM 迁移不改 Casdoor 表；集成对象升级可恢复 |
| 权限 | IM 角色查不到密码与 MFA 原列；两边不能任意写对方业务表 |
| 事件恢复 | 进程中断、乱序、重复、重试及提交时序不会漏掉资料版本变化 |
| 运维恢复 | 同库全量备份及对象存储恢复演练可用，确认写入后的回滚边界 |

建议把实施拆为三个可独立验收的交付：**数据库共库、人员资料读路径统一、旧副本清理**。最终仍是一套人员主数据，但可以把部署迁移问题和业务模型重构问题分别定位。
