# 企业 IM 与 Casdoor 集成分析设计报告

日期：2026 年 11 月 29 日。适用场景：企业内部 IM，包含多组织和部门。

数据库合并的最终目标为同一 PostgreSQL database、人员和组织主资料一份、IM 保留身份与业务扩展；具体设计见[数据库合并设计](2026-11-29-database-consolidation-design.md)。本文的资料投影可用于过渡，共库后的员工资料优先采用受控视图查询，部门副本按实际查询需要缩减为缓存。

建议采用 **Casdoor 统一身份认证与组织人员管理，PrivChat 独立管理通讯关系、会话、消息和平台号** 的架构。客户端使用 Casdoor access token 连接 IM，PrivChat 不再签发用户 access token 或 refresh token，但仍管理设备、连接和业务访问权限。

`todo.md` 作为需求背景，本文回应其中的认证替换、组织人员复用、平台内置助手三个方向。方案以本地 PrivChat `6515c27`、Casdoor `4df245f6` 的源码和迁移文件为依据；数据库结论针对迁移定义，不代表已核验部署数据库。本文仅新增设计报告，不修改程序、配置、迁移或 Casdoor 仓库。

## 一 关键结论

| 问题 | 结论 | 主要设计影响 |
| --- | --- | --- |
| 能否直接使用 Casdoor 认证 | 可以，采用 OAuth 授权码加 PKCE，IM 验证 Casdoor access token | 需要改造身份映射、设备会话、scope、长连接续期，不能只替换公钥 |
| 能否完全复用组织和人员管理 | 可以让 Casdoor 成为唯一维护入口 | IM 仍需保留用户 ID、组织映射和用于查询同步的只读投影 |
| 能否删除 IM 用户表 | 不建议 | 消息发送者、好友、设备、群成员等已有大量本地外键引用 |
| Casdoor 是否缺字段 | 通用身份字段基本够用；企业专有字段需补充约定 | 工号等可放受控 Properties，好友和会话状态留在 IM |
| 好友关系是否放 Casdoor | 不建议 | 复用现有好友表和申请生命周期，部门成员关系不等于好友 |
| 平台号能否免好友发送通知 | 可以，已有服务端发送基础 | 增加平台号目录、默认联系人绑定、发送权限、业务幂等和客户端同步 |
| 文件助手是否复用私人助理 | 复用通用会话和附件能力，不复用其独占所有权模型 | 现有 type 3 是一人独享助手，平台文件助手面向所有用户 |
| 是否需要修改 Casdoor 核心源码 | 第一阶段预计不需要 | 先使用现有应用、组织、Group、Properties、Webhook 和 OIDC 能力 |

“不单独构建组织和人员”应落实为：**只有一个管理来源，允许有服务于 IM 的数据副本**。否则每次加载会话、发送消息、同步联系人都需要访问 Casdoor，身份服务故障会直接影响聊天主链路。

## 二 当前源码与数据库现状

### 现有认证和会话

当前认证包含用户 token 签发、refresh token、设备会话版本和撤销管理。主要位置：

- [token_service.rs](../src/auth/token_service.rs)：`UnifiedTokenClaims`、签发与验签。
- [unified_token_service.rs](../src/auth/unified_token_service.rs)：issue、refresh、introspect、revoke 编排。
- [connect_message_handler.rs](../src/handler/connect_message_handler.rs)：连接认证、设备检查、会话绑定、登录审计。
- [device_manager_db.rs](../src/auth/device_manager_db.rs)：设备状态与 `session_version`。
- [session_manager.rs](../src/infra/session_manager.rs)：连接保存完整 `UnifiedTokenClaims`。
- [token_capability.rs](../src/auth/token_capability.rs)：scope 到 RPC 和消息能力的映射。
- [http/server.rs](../src/http/server.rs)：文件 HTTP 的 `UploadAuthenticator` 目前由内部 token 服务实现。

连接处理器从 `sub` 解析 `u64` 用户 ID，并要求 token 的 `device_id` 等于连接请求中的设备 ID，再用 token 的 `session_version` 验证设备。Casdoor 不是这个私有声明格式。

身份替换也涉及 `account/auth/login`、`account/auth/refresh`、注册 RPC、`/api/service/auth/*`、用户级签发接口及相关客户端调用。外部认证模式下，应显式关闭旧签发和密码登录入口，并消除启动时对用户 JWT 私钥的强制依赖，避免出现第二套可用登录通道。

文件上传授权和 Room ticket 属于资源访问凭证，应独立保留其用途和密钥边界。停止签发用户登录 token，并不意味着取消上传令牌、签名下载链接或频道访问票据。

### 现有核心数据

结构来自 [001_baseline.sql](../migrations/001_baseline.sql)，后续迁移截至 `005_timeline_recovery_audit.sql`。

| 表或模型 | 当前职责 | 本次处理方向 |
| --- | --- | --- |
| `privchat_users` | BIGINT 用户 ID、资料、密码哈希、类型、状态、隐私配置、同步版本 | 保留，普通用户改为 Casdoor 资料投影，增加租户归属 |
| `privchat_devices` | 用户设备、会话状态和版本 | 保留，剥离对内部 JWT 声明的依赖 |
| `privchat_refresh_tokens` | 内部 refresh token 的摘要及状态 | 外部模式停止新增，迁移完成后再清理 |
| `privchat_friendships` | 有方向的联系人关系、状态、来源、备注、申请信息、同步版本 | 保留，负责普通好友 |
| `privchat_blacklist` | 黑名单 | 保留，增加组织策略边界 |
| `privchat_channels` | 私聊或群聊主体、来源、消息摘要、成员版本 | 保留，增加租户与平台用途属性 |
| `privchat_channel_participants` | 频道参与者 | 保留，用于成员和访问校验 |
| `privchat_user_channels` | 用户会话视图、隐藏、静音、置顶、未读等 | 保留，平台会话继续使用 |
| `privchat_groups`、`privchat_group_members` | 聊天群及其成员角色 | 保留，与 Casdoor Group 分工明确 |
| `privchat_messages`、`privchat_commit_log` | 消息和增量同步日志 | 保留原有时间线机制 |
| 附件对象及消息引用表 | 文件对象、加密信息和消息引用 | 文件助手直接复用 |

目前用户表的 `username`、`phone`、`email` 分别全局唯一，核心用户和频道表没有 `tenant_id`。`business_system_id` 在用户模型中定位为业务来源审计字段，不能当成已实现的租户隔离。

数据库频道类型为私聊 `0`、群聊 `1`，wire 层对应私聊 `1`、群聊 `2`，相关代码还存在 Room 路径。增加平台用途时，推荐继续使用 Direct，不新增一种互相混淆的数值频道类型。

### 已有平台号基础

[config.rs](../src/config.rs) 的 `init_system_users` 当前只初始化 ID 为 `1` 的系统消息账号。文件助手仅有未来扩展注释，不能算作已实现功能。

[admin.rs](../src/http/routes/admin.rs) 已提供：

- `POST /api/service/system-messages/send-to-user`：确保系统账号与目标用户存在私聊，并发送消息；支持指定 System 或 Bot 发送者，不要求先添加好友。
- `GET /api/service/system-messages/senders`：列出 System 和 Bot 候选发送者。
- `POST /api/service/messages/send`：服务端指定发送者发送消息，已有 `dedup_key` 参数。
- `POST /api/service/direct-channels/ensure`：创建私人助理与其主人的独享关系。

[assistant_direct.rs](../src/service/assistant_direct.rs) 的 type 3 私人助理会建立双向好友，限制唯一主人，并保护该关系不可删除和拉黑；不适合作为所有用户共享的文件助手。

现有系统发送接口仍有本次需求相关的缺口：

| 缺口 | 具体依据与影响 |
| --- | --- |
| 指定用户发送接口没有业务幂等参数 | handler 传入 `dedup_key: None`，超时重试可能产生重复通知 |
| 服务凭证未表达平台号授权范围 | `verify_service_key_with_manager` 只返回验证成功或失败；handler 未据此绑定允许的发送账号、租户和模板 |
| 创建频道不等于会话视图完整 | `ensure_direct_channel_for_admin` 直接调用 repository；repository 创建频道与 participants，但该调用路径未显式确保 `user_channels`、缓存索引和实体变更提示 |
| System 消息类型不产生普通未读增量 | `MessageService::send_message` 对 `ContentMessageType::System` 跳过普通未读增加；通知卡片不能仅因发送者是系统账号就都采用该类型 |
| 用户向系统账号的事件回调是尽力投递 | `send_message_handler` 中的 `system_user.message_received` 失败只记录告警，不能单独承担必须执行的业务命令 |

上述结论来自静态调用路径，尤其会话视图问题应在实现阶段用“全新用户首次收通知”的端到端用例核验，不能把接口存在等同完整体验已通过。

## 三 架构方案比较与推荐

| 方案 | 做法 | 优点 | 代价与适用性 |
| --- | --- | --- | --- |
| A 统一身份加 IM 投影 | Casdoor 签发用户凭证；IM 验证并映射本地身份，保存自己的业务数据 | 满足目标，保留 IM 既有模型，职责清楚 | 需要同步与撤销机制；推荐 |
| B Casdoor 登录后换发 IM token | Casdoor 验证身份，再使用当前签发器生成设备绑定 token | 对现有连接协议改造相对较小 | 仍有 IM 用户 token 签发，不满足本次预期，仅作为方案对比 |
| C IM 直接共用 Casdoor 用户和组织数据库 | 消息和关系直接引用或查询身份库 | 表面上减少资料副本 | 跨服务数据库耦合、ID 类型冲突、升级及可用性成本高；不推荐 |

采用 A。Casdoor 用户登录凭证、IM 连接会话、业务服务身份是三个独立概念。

```mermaid
flowchart LR
    C[企业客户端] -->|授权码与 PKCE| IDP[Casdoor]
    IDP -->|access token| C
    C -->|access token 与设备信息| AUTH[IM 外部认证适配]
    AUTH -->|JWKS 及必要的状态查询| IDP
    AUTH --> MAP[身份映射与设备会话]
    MAP --> CORE[好友 群 会话 消息 文件]
    IDP -->|Webhook 与定期对账| DIR[组织人员只读投影]
    DIR --> MAP
    BIZ[通知及支付等业务服务] -->|受限服务身份| PA[平台消息入口]
    PA --> CORE
    CORE --> DB[(PrivChat PostgreSQL)]
```

业务服务可以后续使用 Casdoor 机器身份和 client credentials，但其 token 应由独立 audience、scope 和入口接收，不得作为员工身份进入普通聊天连接。

## 四 Casdoor 身份集成设计

### 核对本地 Casdoor 能力

本地源码已经包含 OIDC discovery、应用级 JWKS、token introspection、revocation、PKCE S256，以及后端登出 token 生成逻辑。

- [token_jwt.go](../../casdoor/object/token_jwt.go) 的签发函数将 `sub` 设置为 `User.Id`，不是数值 IM ID，也不是 `owner/name`。
- access token 使用 `tokenType: access-token`，ID token 为 `id-token`，有不同的 `jti`；`scope` 是字符串，PrivChat 当前使用字符串数组。
- 默认 `aud` 为 `application.ClientId`；共享应用存在组织后缀分支，传入 `resource` 时 access token 的 audience 也会改变。
- [wellknown_oidc_discovery.go](../../casdoor/object/wellknown_oidc_discovery.go) 支持组织独立 issuer；实际 issuer 取决于组织和应用配置。
- [token_logout.go](../../casdoor/object/token_logout.go) 生成带 `events`、`sub`、可选 `sid` 的登出 token；不能由此推断每个已部署应用已经配置回调。

第一阶段为每个企业组织登记明确的应用与信任配置，优先使用容易核验的独立应用配置。若采用共享应用，需要测试组织后缀、实际 issuer 和 audience 的组合，不用模糊字符串匹配放宽验证。

### 登录与验签流程

1. 桌面端、移动端使用系统浏览器完成授权码流程与 PKCE S256；客户端校验回调 `state`，OIDC 登录校验 `nonce`。Web 可按已有部署使用服务端 BFF 保存 refresh token。
2. 客户端获得 Casdoor access token。refresh token 留在客户端安全存储或 BFF，IM 服务不接管其签发和刷新。
3. IM 按预配置的 issuer、application、JWKS 地址验证 token。未验证的 `iss` 只可用于匹配本地信任配置，不能据它向任意地址抓取密钥。
4. 校验算法白名单、签名、issuer、audience、有效期和用途，按配置核对授权方及 IM scope。明确拒绝 ID token、refresh token、logout token，以及其他业务应用 token。
5. 用经过验证的 `issuer + sub` 查身份映射，获取本地 `user_id`、租户和有效状态。首次投影还应通过受信任目录 API 或同步数据核实人员与组织归属。
6. 校验或注册设备，建立连接会话，随后沿用既有 READY、实体同步和消息补差流程。

授权码与 PKCE 的选择依据 [OAuth 2.0 Security BCP](https://www.rfc-editor.org/rfc/rfc9700.html)。access token 应校验 issuer、audience、签名、有效期并隔离不同 token 用途，参见 [JWT Access Token Profile](https://www.rfc-editor.org/rfc/rfc9068.html)。Casdoor 当前声明采用其自身的 `tokenType` 约定，不能未经验证便宣称其默认 token 完全符合 RFC 9068。

JWKS 按 issuer 和 `kid` 缓存，未知 `kid` 触发有频率上限的刷新，保留合理的密钥轮换重叠期。身份服务暂时不可用时，有效缓存密钥可以继续做验签；需要在线核实而无法完成的开户、组织变更和设备重新授权应返回可重试失败。不能把网络失败当作验证通过。

### 内部身份上下文

建议新增统一的 `AuthenticatedPrincipal`，供连接、RPC、HTTP 文件访问使用。它表达已验证的身份结果，不是新签发的 token：

```text
user_id                  本地 BIGINT 用户 ID
tenant_id                当前企业边界
issuer / external_sub    外部身份定位
client_id                受信任的调用应用
capabilities             显式映射后的 IM 能力
token_id_or_fingerprint  issuer 与 jti 的组合，或 token 摘要
expires_at               外部凭证到期时间
device_id                IM 设备标识
device_session_id        IM 服务端设备会话记录
identity_epoch           本地撤销代次
oidc_sid                 可选的外部登录会话关联
```

不把手机号、邮箱、用户名作为身份合并键；改名、换手机号不能生成新聊天身份。Casdoor `User.Id` 在当前 Go 模型中仅标注索引，集成层应检查非空和重复值，把稳定唯一性作为数据契约验证，发现冲突时拒绝自动关联。

Casdoor scope 必须通过应用专属白名单映射为 IM 能力，例如配置 `im:connect`、`im:messaging` 等范围。`openid profile email` 不应自动获得完整聊天权限，未知或缺失 IM 权限应拒绝；Casdoor `IsAdmin` 也不能自动变成 IM 平台管理员。

### 设备绑定和强制下线

Casdoor 普通 bearer token 默认不包含 IM 的设备绑定声明。客户端填写一个 `device_id` 只能标识设备，无法证明它是该设备；把旧代码中的 `device_id` 和 `session_version` 校验直接删除，会降低原有保护。

推荐保留现有设备表，新增外部身份会话记录，保存 token 摘要或 `issuer+jti`、设备 ID、外部到期时间、撤销状态及代次。连接只使用服务端当前有效会话，不能把“读取当前版本后立即绑定”当作旧 token 已失效的证据。

设备安全分两层实现：

- **连接撤销**：踢设备后撤销其会话，拒绝旧 token 与该会话的恢复，并跨节点断开连接；退出全端时推进用户身份代次并拒绝旧授权记录。
- **设备重新授权**：被踢设备不得仅凭同一 bearer 换一个 device ID 自行恢复。注册新设备或重新激活需要新的交互登录授权，以及设备密钥挑战；服务端把 OAuth 登录事务关联到该设备公钥并保存绑定。如何将授权码回调与 IM 设备绑定，是 SDK 与认证适配必须共同实现的契约。

若第一阶段只实现 bearer 接入与设备标签，应明确其限制：它能够撤销已知会话，但不能单靠标签阻止持票人冒充新设备。企业版发布前必须完成设备重新授权用例。可评估 Casdoor 的 DPoP 能力，但 HTTP 的 DPoP 验证不能原样套用在 TCP 或 QUIC 私有协议上。

外部 access token 到期时，IM 连接授权也应到期。第一版可在到期前通知客户端，刷新后重连并从本地同步游标恢复；后续再增加同用户、同租户、同设备的连接内重新认证。过期检查应同时覆盖 RPC、消息写入和订阅投递，不能只在首次连接检查。

### 登出和停用传播

Casdoor token 验签通过并不保证账号此刻仍有效。建议组合使用短期 access token、登录时状态核验、停用事件、后端登出回调和定期对账。

离职或禁用事件应更新本地状态、推进撤销代次、撤销设备会话、断开全部节点连接，并阻止新连接及后续收发。事件接收端须验证来源并防重放，事件可能重复和乱序，恢复启用也必须重新核实当前状态。

后端登出按已验证的 `issuer + sid` 定位关联会话；无法可靠建立 sid 关联时，只能采用明确的用户级撤销策略，不能假定 access token 必有 sid。登出 token 的验证规则参见 [OIDC Back Channel Logout](https://openid.net/specs/openid-connect-backchannel-1_0.html)。

## 五 组织人员与好友的数据边界

### 企业组织和部门

本地 Casdoor [Organization](../../casdoor/object/organization.go) 是账号组织，包含登录、密码、MFA 等策略；[Group](../../casdoor/object/group.go) 包含 `ParentId`、负责人、类型、启用状态和 Properties，用户模型包含 `Groups`。它们能够承载企业组织与基础部门层级，但 Group 也可能表示权限集合，接入时需登记哪些 Group 属于通讯录部门。

推荐约定：

| 业务概念 | 来源 | IM 中的处理 |
| --- | --- | --- |
| 独立企业或隔离组织 | Casdoor Organization | 映射到 IM tenant |
| 企业内部部门 | Casdoor Group 及父子关系 | 同步为只读目录树 |
| 员工姓名、头像、联系方式、启停状态 | Casdoor User | 投影到本地用户资料 |
| 工号、主部门、岗位编号等 | 受控 User 或 Group Properties | 仅同步必要字段，按访问权限展示 |
| 好友、备注、申请、黑名单 | IM | 使用现有业务表 |
| 聊天群、群管理员、禁言、已读状态 | IM | 使用现有群和消息模型 |

同一家企业的部门不必拆成多个 Casdoor Organization。不同企业默认采用不同 tenant；跨企业通讯默认关闭，未来作为明确授权的外部联系功能扩展。

当前 Casdoor User 有一个 `Owner`，不能直接理解为一个账号可无条件同时属于多个企业组织。第一阶段不同组织下的账号映射为不同 IM 身份，即使邮箱相同也不自动合并。若后续需要一个自然人切换多个企业，应单独设计自然人与企业任职关系，再调整身份映射。

工号等 Properties 应限制修改者，并形成字段名、类型、是否必填及唯一性约定。自由字符串属性本身不提供关系外键、字段唯一性和业务审批。复杂任职、编制、任职历史应由 HR 或目录扩展服务管理，不要无限扩充身份对象。

### 保留 IM 用户投影

建议保留 `privchat_users.user_id` 和现有外键。普通员工不再维护本地密码，不接受 IM 端直接修改 Casdoor 所有的姓名、头像等字段；可从 IM UI 跳转统一账号中心。

IM 自己维护 `user_type`、业务状态、隐私设置、二维码、同步版本等字段。联系人备注属于观察者的关系信息，继续放 `privchat_friendships.alias`，不能改被备注人的 Casdoor 姓名。

本地用户名建议使用可空、全局安全的内部值；外部 `Name` 放身份映射表，展示和查询另用租户范围的目录字段。手机号和邮箱作为资料取消全局唯一约束，按业务需要增加非唯一查询索引。确需在租户内唯一的字段，应另外定义正规化与唯一性规则，不能由 Casdoor 存在该字段就推断它必定唯一。

### 同事关系与好友关系

企业内部建议允许同租户、通讯录可见且未被策略禁止的员工直接发起私聊，不强制互加好友；好友用于常用联系人和个人备注。跨租户关系默认拒绝。

这需要修改当前 [send_authorization.rs](../src/service/send_authorization.rs) 中依赖好友、删除状态、黑名单和隐私配置的策略，明确“删除常用联系人”是否仍允许同事联系。建议企业租户开启同事直聊时，删除好友不取消同事通信资格；黑名单是否可阻止同事联系由企业策略决定，默认仍尊重个人拉黑。

普通好友仍使用现有申请与状态机制，不搬进 Casdoor Group，也不塞进用户 Properties。人员数为 N 时，不为全体同事生成两两好友记录；通过目录成员关系和发送授权推导同事资格。

### 目录同步

采用“上线前全量导入、Webhook 驱动更新、定期对账、登录时补齐”的组合。这样从未登录 IM 的员工也能被查到并接收平台通知。

本地 Casdoor 已有 [Webhook](../../casdoor/object/webhook.go)、[WebhookEvent](../../casdoor/object/webhook_event.go) 和重试 worker；不要再设计一套重复的发送队列。但需要实测用户、组织、Group、成员关系各变更路径产生的事件及载荷，不能假定所有变化都天然有完整增量事件。

接收端先可靠存储事件再确认，按主体串行刷新当前目录状态；优先把事件当作重新读取的触发器，避免旧载荷覆盖新状态。删除需确认权威状态；全量分页失败不能当成用户已被删除。定期完成全量核对，并记录同步延迟、失败和数据冲突。

## 六 多组织隔离设计

Casdoor 负责区分身份组织，IM 负责隔离消息数据。仅在 token 增加 organization 字段不能实现后者。

建议普通 IM 用户一条记录归属一个 tenant；平台系统账号可作为共享非人主体，但每条平台会话归属目标员工 tenant。所有读写请求从已认证上下文取得 tenant，不信任客户端自报的 tenant。

隔离至少覆盖：

- 人员搜索、详情、二维码解析、好友申请和实体同步。
- 私聊创建、群创建、邀请、成员查询、历史和全文搜索。
- 附件上传归属、消息引用、下载授权、秒传认领和配额。
- 在线状态、输入状态、已读、Push、离线队列及 Room。
- 服务 API、管理后台、Webhook、事件载荷和跨节点派发。
- 缓存、幂等键、同步 scope 与游标。已有全局序列可以保留，但每个查询必须限定授权数据范围。

频道加入 `tenant_id`，普通群和私聊的人员必须属于该 tenant。平台号作为显式例外参与，不使用“tenant 为空即全局放行”的通用逻辑。若选用数据库复合外键或 RLS，还需明确共享主体的例外规则、连接池上下文和后台 worker 的执行身份。

尤其需要审视 `entity/sync_entities`：它当前支持用户、好友、群、频道等实体；某个用户 ID 出现在客户端 scope 中，不应因此自动授权读取跨租户资料。

## 七 平台号与默认联系人设计

### 平台号类型和行为

平台号继续使用 `privchat_users` 的 System 类型，新增独立的平台目录保存用途与策略，不给它们分配员工登录权限，也不要求在 Casdoor 中伪造员工账号。

| 平台号 | 标识示例 | 用户发消息 | 后台发消息 | 默认联系人 | 提醒策略 |
| --- | --- | --- | --- | --- | --- |
| 文件助手 | `file_helper` | 允许文本和附件 | 仅允许明确的文件处理结果等 | 是 | 自己发送的内容同步其他设备，默认不额外 Push 自己 |
| 系统通知 | `system_notice` | 默认禁止 | 系统通知服务 | 是 | 按通知类别处理未读和免打扰 |
| 支付助手 | `payment_assistant` | 默认禁止 | 支付服务，限定模板 | 是 | 默认正常通知；必要类别的策略需另行定义 |

标识是稳定业务代码，底层账号使用已有 BIGINT ID；保留系统消息 ID `1` 的兼容关系，新账号由受控初始化分配，不擅自假定保留区中的其他 ID 尚未占用。

平台账号本身可以全局共享，**每个用户与它的会话独立**。用户 A 与文件助手的历史不属于用户 B；任何后台服务也不能通过平台号取得所有用户会话的读取权限。

### 默认关系与会话创建

推荐新增 `platform_account_bindings`，与普通好友关系分开建模：员工投影创建时，在同一事务建立所有适用默认平台号的绑定。历史员工用可恢复批处理补齐；新增平台号时先完成绑定回填，再发布为已向该租户启用。

绑定表示默认联系人，不表示提前创建聊天记录。客户端首次点击或平台首次发消息时，幂等创建 Direct 频道、participants、必要的用户会话视图，并发布实体变更；并发创建由唯一约束兜底。

客户端默认在联系人中显示这些平台号；会话列表在首次使用或首次消息后出现。可隐藏会话、静音及清理本地历史，但不能通过普通删除好友取消系统绑定。是否默认置顶属于产品设置，建议默认不置顶。

这会产生约 N×K 条平台绑定，K 为平台号数量；属于线性增长，不是全员互加好友的平方增长。共享系统号无需形成可被它主动登录和拉取的百万会话聚合视图，应检查通用缓存加载是否会为此展开所有会话。

若现有 SDK 只能读取 friend 实体，可做兼容投影把平台联系人合并到联系人列表，但必须带上平台类型和策略字段，并在服务端拦住删除、拉黑、邀请入群等不适用操作。推荐协议新增 `platform_account`、`platform_binding` 实体及版本同步，而不是伪造双方普通好友。

### 发送授权

平台免好友发送应是一个明确的授权分支：调用服务拥有指定 tenant、平台号和模板的发送权限，目标是该 tenant 的有效员工，绑定有效，随后进入既有消息事务。普通用户不能通过填写平台 `sender_id`、伪造 metadata 或 `create_source` 获得同等权限。

普通用户给平台号发消息仍校验会话成员资格及平台策略。文件助手允许，系统通知和支付助手拒绝；消息发送、转发、`sync/submit` 等所有写入口共用同一授权判断。附件读取继续按具体消息引用和会话归属授权。

目前服务 key 验证是统一的成功或失败，不足以表达“支付服务只可用支付助手发给本租户人员”。建议每个业务服务拥有独立身份与授权记录；校验结果返回 `ServicePrincipal`，再校验允许的平台号、租户、模板及频率。

现有可指定任意 sender 的 `/messages/send` 应仅保留给明确授权的管理主体，不能让普通通知服务借此绕过平台号限制。`ensure_system_sender` 也应检查账号状态与平台目录登记，不能只查类型值。

### 文件助手

第一版采用“用户与文件助手的一对一 Direct”，不采用自己给自己发消息。当前私聊逻辑拒绝两端为同一用户，保留两端模型可减少协议、会话唯一索引和 SDK 改动。

文件上传、分片续传、消息附件引用、对象加密、下载鉴权和多端同步均沿用现有能力。原始消息 sender 保留为用户本人，其他设备通过同一频道的提交日志补齐；不再伪造一条助手回声，否则会出现两条文件消息和错误未读。

实现时核验同一用户其他设备确实能收到发送者设备提交的消息，以及本人消息不会按对方消息计未读。文件永久保存、存储配额、清理策略、离职归档均需配置，不能因名为文件助手就承诺无限期保存。转发文件继续产生有效的目标会话引用，不公开对象地址或内容密钥。

### 系统通知和支付助手

区分“系统账号发出的业务消息”和“聊天过程中的系统灰条”。业务通知可以使用现有文本或受支持的卡片表示并产生未读；群成员变更等灰条继续使用 System 类型。卡片支持范围需随协议和 SDK 一同确认。

支付助手只是可信业务事件的展示入口。业务载荷建议包含 `event_id`、`event_type`、订单引用、发生时间和展示参数；订单与资金结果以支付服务为准，打开卡片后再调用支付业务 API 校验当前状态及用户权限。第一阶段不扩展 Casdoor 的 Balance，也不在 IM 消息中执行扣款。

来源标识由服务端平台目录生成，客户端按账号 ID 和可信字段展示认证标记；用户自定义昵称或消息 metadata 不能控制平台身份标识。链接只允许已登记的业务路由。

## 八 平台消息接口和可靠性

### 推荐接口契约

可在现有服务接口上演进，以下是建议契约，尚未实现：

```text
POST /api/service/platform-messages/send

tenant_id
account_code
recipient_user_id
event_id
template_code
template_version
parameters
```

`tenant_id` 必须属于调用服务的允许范围；普通单租户服务可以由认证上下文直接确定。`account_code` 由平台目录解析，调用方不能自由指定任意员工为 sender。通知服务若按外部身份定位用户，应使用受控的身份映射查询，避免通过手机号误发。

响应返回 `message_id`、`channel_id`、`pts`、`created_at`、`inserted`。成功表示消息已经持久化，不能表示对方设备已收到或已读。全员通知使用异步任务，返回 `job_id` 并暴露逐目标进度；小批量可以先调用单用户接口。

### 提交与投递流程

```mermaid
sequenceDiagram
    participant B as 业务服务
    participant P as 平台消息服务
    participant D as PrivChat 数据库
    participant W as 投递 worker
    participant C as 用户设备
    B->>P: 服务身份 目标员工 业务事件
    P->>P: 校验租户 平台号 模板 绑定
    P->>D: 确保私聊与会话视图
    P->>D: 原子提交幂等记录 消息 pts commit outbox
    D-->>P: 已持久化结果
    P-->>B: message_id 与 inserted
    W->>D: 读取待投递事件
    W->>C: 实时投递或唤醒推送
    C->>P: 按游标补差及推进已读
```

复用 [message_repo.rs](../src/repository/message_repo.rs) 的 `create_message_and_commit_atomic` 和既有 dispatch outbox，不另建一条只发 socket、不存历史的通知通道。投递可重试、客户端去重，实现用户视角不重复的结果，不承诺网络严格只送一次。

业务幂等作用域至少包含 `tenant_id + 调用服务 + account_code + recipient_user_id + event_id`，不能只用订单 ID；同一事件发给不同人、不同平台号不应互相吞掉。保存规范化请求摘要，相同幂等键且参数不同返回冲突，相同参数返回原消息。

当前消息 dedup 清理逻辑会删除到期键，重要业务事件的防重期限不能只依赖它。建议增加业务通知账本，唯一约束上述作用域，并与消息在同一个 PrivChat 数据库事务提交；账本保留策略应覆盖业务服务允许的重放期。不同数据库间不宣称原子事务：支付等业务先提交自己的业务 outbox，再调用 IM。

会话创建先提交而消息提交失败可以留下空会话，由幂等重试复用；对外成功必须等待消息事务完成。用户视图、实体失效提示、未读和 `last_message` 的更新需要可恢复机制，避免消息持久化后因进程崩溃而列表永久缺失。现有 outbox 能力可复用，但这些副作用是否全部可重放仍需实现时验证。

全员通知按 tenant 分批展开为独立收件人任务，带游标、限速和取消状态，不创建一个让所有员工共享历史的系统群。离线队列和厂商 Push 是投递加速层，持久消息与同步日志负责补差。

## 九 建议的数据模型增量

以下为逻辑设计，不是已执行的建表 SQL。字段长度、枚举和索引应在实现前形成正式迁移。

| 新增模型 | 关键字段与约束 | 用途 |
| --- | --- | --- |
| `identity_providers` | `provider_id`、信任的 issuer、discovery、JWKS、允许的 client、audience、scope 映射 | 管理外部认证信任配置 |
| `tenants` | `tenant_id`、`provider_id`、Casdoor organization 定位、状态；来源定位唯一 | 组织本地映射及 IM 策略 |
| `external_identities` | `user_id`、`tenant_id`、`provider_id`、`issuer`、`subject`、外部 owner/name、同步状态；`UNIQUE(provider_id, issuer, subject)` | 字符串身份到 BIGINT 的稳定映射 |
| `directory_groups` | 本地 ID、tenant、外部 Group 定位、父节点、展示名、状态、同步版本 | 只读部门目录 |
| `directory_memberships` | tenant、部门、user、主部门等；成员关系唯一 | 一人多部门和通讯录查询 |
| `external_auth_sessions` | 用户、设备、token 标识或摘要、到期、撤销代次、可选 sid、设备公钥绑定 | 外部 token 对应的 IM 设备会话 |
| `platform_accounts` | `account_id`、唯一业务 code、System user_id、用途、收发策略、状态、配置版本 | 平台号目录 |
| `platform_account_bindings` | tenant、user、account、默认标记、状态、同步版本；组合唯一 | 默认平台联系人 |
| `service_grants` | 服务身份、允许的 tenant、platform account、模板、能力及配额 | 限制业务服务的发送范围 |
| `directory_event_inbox` 与同步检查点 | 来源、可用事件标识或摘要、主体、处理状态、重试、扫描批次和游标 | 目录事件可靠接收及对账 |
| `platform_notification_ledger` | 业务幂等作用域、请求摘要、message_id 与 message_created_at、状态 | 长期事件防重和发送审计 |

`message_created_at` 与消息表的时间分区及复合主键保持一致；需要数据库外键时不能只引用 `message_id`。外部 provider 的别名或 issuer 更换必须通过显式迁移关联旧身份，不能在登录时创建重复用户。

已有表的主要增量：

- `privchat_users`：增加普通员工的 `tenant_id`、认证来源和本地撤销代次；员工密码为空；调整资料唯一约束。外部身份字段集中到映射表。
- `privchat_channels`：增加 `tenant_id`、可选 `platform_account_id` 与频道用途；私聊仍沿用原类型。平台属性由服务器设置，不能只依赖客户端可传的 source。
- 群、好友、黑名单、附件等：结合现有主键逐项补齐 tenant 可验证性；是否冗余 tenant 字段由查询和约束选择决定，但授权覆盖不可省略。
- 同步协议与缓存：增加平台目录及绑定实体，部门目录提供分页读取与变更版本；更新缓存失效和 SDK 数据库。

先保持本地 `user_id` 不变，以降低消息外键迁移风险。已有全局 Direct 唯一索引对“一个普通用户只属于一个 tenant”的方案仍可成立；若未来同一对 user ID 要在多个 tenant 各开私聊，必须同步调整索引、锁键、缓存键和所有查询。

## 十 改造范围与实施顺序

| 阶段 | 交付内容 | 完成条件 |
| --- | --- | --- |
| 1 身份契约和现有数据映射 | 明确企业与部门边界、应用和 token 实例、旧用户关联清单 | issuer、sub、audience、scope、账号停用与设备授权契约可验证 |
| 2 租户和目录投影 | 新增映射及只读目录、回填 tenant、处理资料唯一冲突 | 不丢失既有 user_id，同组织查询正确，跨组织访问拒绝 |
| 3 外部认证 | 统一 Principal、Casdoor 验签、设备会话、HTTP 文件认证、续期及撤销 | 普通用户所有入口统一认证，旧签发通道关闭 |
| 4 平台号 | 三个平台目录、默认绑定、受限服务 API、业务幂等、会话补齐 | 新用户和既有用户均可发现，离线历史可恢复，权限符合号的用途 |
| 5 企业通讯体验 | 部门目录、同事直聊策略、客户端展示、运维指标 | 多端及跨组织负向用例通过，变更与离职可及时传播 |

PrivChat 服务端主要涉及 `server.rs` 的认证组件装配、connect handler、SessionManager、认证与能力中间件、文件 `UploadAuthenticator`、用户与频道仓库、发送授权、服务 API 和 entity sync。协议库、Rust/TypeScript/Kotlin SDK 及实际使用的客户端也要同步变更，不能只改服务端后宣称可用。

Casdoor 第一阶段只调整受控应用配置、组织与 Group 约定、Properties 权限及 Webhook 配置。现有扫码登录场景需要与 Casdoor OAuth 登录事务衔接，场景确认本身不得绕过 Casdoor 凭证生命周期或重新启用 IM token 签发。

迁移使用追加式版本，不修改已发布基线。当前仓库已有 `003` 至 `005`，落地时从当时尚未占用的下一个版本开始；重新构建后通过正式 `privchat migrate` 执行。上线前先备份和演练，不通过重置数据库来完成身份替换。

旧用户必须通过管理员可审核的关联清单或同时证明两侧账号归属来绑定，禁止仅凭相同邮箱自动合并。新外部账号不匹配旧 user_id 时，应报告冲突，不能悄悄创建一个丢失历史的新身份。

切换可采用受控试点，但每个用户的认证来源必须明确；不要在 Casdoor 验证失败时自动回退到旧 token。旧 refresh token 在切换截止点统一撤销，待保留期限结束后再删除遗留认证数据。回滚仅回滚应用和明确可逆的配置，已经产生的新聊天数据继续保留。

## 十一 验收与容量评估

| 验收范围 | 必须验证的行为 |
| --- | --- |
| Token 与密钥 | 正常登录；错误 issuer、audience、应用、算法、过期、ID token、refresh token 拒绝；JWKS 轮换；未知 kid 刷新限流 |
| 身份一致性 | 重复首次登录只生成一个映射；改名和改手机号保持原 ID；相同邮箱跨组织不合并；冲突 subject 拒绝 |
| 设备与会话 | 单设备踢出、全端退出、旧票重连、换 device ID 绕过、到期长连接、刷新恢复、多节点断开 |
| 组织隔离 | 猜测他租户 ID，搜索、详情、好友、群、历史、实体 scope、附件、秒传、服务发送等入口均无越权 |
| 目录变更 | 员工加入、改名、禁用、删除、部门转移；事件重复、乱序、遗漏；全量扫描中断不误删 |
| 默认平台号 | 新用户、历史用户、尚未登录用户都适用；首次点击或首次收信创建完整视图；并发只生成一个频道 |
| 平台权限 | 不能冒充平台号；通知服务不能用支付助手；不能向未授权租户发信；只读号拒绝全部用户写入口 |
| 文件助手 | 用户其他设备收到同一条消息；无回声重复；附件权限与转发引用正确；另一用户不可见 |
| 消息可靠性 | 提交后崩溃、超时重试、outbox 重放、离线恢复、未读与列表修复；重复 event 返回原消息，变更参数返回冲突 |
| 客户端兼容 | 平台身份可信展示、联系人同步、灰条与业务通知区别、隐藏后再收通知、旧版客户端行为明确 |

测试应覆盖真实 PostgreSQL 事务、实际 Casdoor 测试应用和至少两种实际使用的客户端。当前只进行分析，不将源码中的测试文件存在视为这些验收项已通过。

尚无用户量、同时在线量、峰值通知量、平均消息大小和附件保留期输入，本文不做“百万并发”或固定机器配置承诺。容量核算至少区分：普通聊天写入、平台通知批量展开、目录全量同步、共享平台号缓存加载和附件流量。

平台通知若发给 N 名员工，当前模型应按 N 条消息及相应日志、投递任务估算；异步任务控制峰值，不能把一次 API 调用视为一次数据库写入。压测时暂停目录大扫描或对其限速，观察数据库锁、连接池、outbox 积压和补差耗时。

## 十二 待产品评审的默认选择

以下默认值可用于第一版设计，不影响先完成源码分析：

| 决策 | 建议默认值 |
| --- | --- |
| 企业与部门 | 企业对应 tenant，部门对应受控的 Casdoor Group 树 |
| 跨企业通信 | 默认关闭 |
| 同企业同事直聊 | 默认允许，遵守目录可见性和黑名单策略 |
| 人员资料编辑 | Casdoor 单一入口，IM 只读同步 |
| 平台联系人 | 默认全部显示，允许静音和隐藏会话，不能删除绑定 |
| 平台会话出现时机 | 首次点击或首次消息，不提前创建全部空会话 |
| 系统通知与支付助手 | 默认只读，按业务通知产生未读 |
| 文件助手 | 普通 Direct，本人原消息多端同步，不生成回声 |
| 平台后台权限 | 每服务独立身份，绑定租户、账号与模板 |
| 离职数据 | 禁止访问，保留历史与审计；保存期限另行配置 |

实施前需要进一步确认：是否存在集团跨组织通讯、是否要求同一自然人跨企业切换、设备信任强度、文件保留期，以及实际启用的平台业务通知模板。这些会改变授权和容量设计，但不改变 Casdoor 负责身份、IM 负责通讯数据的职责划分。
