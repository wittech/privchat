# PrivChat / Casdoor 原生 user 改造与验证

本记录替代此前保留兼容视图的验证结论。用户要求是 Casdoor `user` 完全替代
`privchat_users`；最终实现不保留旧表、兼容视图或旧用户数据库列。
实际业务数据库尚未执行迁移。

## 最终实现

- 所有 src 运行期 SQL 直接查询物理 `"user"`，不再引用 `privchat_users`。
- Rust 用户模型使用 Casdoor name/avatar、状态布尔值和原生时间字段；数字 user_id 与
  Casdoor 字符串 id 分开。username/avatar_url 等旧键仅用于公共协议及展示资料适配。
- 密码由 Casdoor 管理，删除 IM 密码模块、本地密码注册/登录/refresh 和示例 AuthService。
- Casdoor 源码补齐 user_id、user_type、privacy_settings、sync_version、business_system_id、
  qr_key 六个只读映射扩展字段；email 扩至 255、display_name 扩至 128。
  已应用至相邻 casdoor 仓库，保留其原有改动；pbkdf2-sm3 新组织默认值补丁亦已应用。
- 006 显式合表过程保留原数字 ID、二维码和同步序列高水位，将 22 个用户外键指向 Casdoor，
  然后删除旧表及其旧 ID 序列。不迁移密码，不按邮箱自动关联身份。
- 001 至 005 发布迁移保持不变；新安装也先执行历史基线，再通过显式合表完成切换。
- 所有认证模式使用同一个物理目录；连接池设置受校验的 schema 搜索路径并核验物理表和外键。
- 用户资料、隐私、二维码、好友/群/频道/消息关联、封禁删除、设备和 token 校验改用原生字段。
- 原生表触发器推进资料版本、撤销敏感变更涉及的设备与 refresh、通知节点清理缓存。
  目录监听中断时拒绝授权，恢复后重新认证。
- 本人资料更新仅写 display_name/avatar，避免旧对象全字段回写撤销 Casdoor 并发封禁。
- OIDC 使用固定官方 SDK 提交验证签名与信任字段，并进行在线 introspection。
- SessionManager 使用 DashMap，补齐过期检查及目录失效回归。

## 验证环境

Rust、固定版本相邻源码、flatc、PostgreSQL 16.6、Redis 7.4.2 和 XORM 小型验证项目均位于
/private/tmp/privchat-*。未安装到系统目录。Rust 验证副本使用与工作区一致的 src/migrations/tests，
编译时数据库已完成原生 user 切换，旧表不存在。数据库和 Redis 均为任务专用临时实例。

## 检查结果

- PostgreSQL 16.6 与 PGlite 合表回归均通过：旧表/视图及旧序列不存在、旧列不存在、
  原生字段读写、长邮箱/昵称保留、映射错误回滚、密码保留且不泄漏、数字 ID/二维码保留、
  同步版本、封禁撤销、索引执行计划、22 个外键及序列高水位。
- Casdoor XORM 1.1.6 标签检查通过：六列只读映射、JSONB、原 owner/name 复合主键、
  email/display_name 列宽。Go 补丁反向校验与 user.go 的 gofmt 检查通过。
- 最终范围内 Rust 测试：60 项通过，0 失败、0 忽略；其余单测按范围过滤，未运行全项目测试。

| Rust 测试范围 | 通过数 |
| --- | ---: |
| OIDC 信任校验 / 旧 token 签发 / 会话并发到期与目录中断 / 原生用户模型 / 原生时间解析 / 昵称校验 | 20 |
| 助理直接投递（真实 Redis 与 PostgreSQL） | 9 |
| Casdoor 原生目录与令牌 | 1 |
| 设备会话恢复 | 2 |
| 实体同步版本 | 4 |
| 好友资料同步与缓存过期 | 3 |
| 迁移器事务、摘要、互斥 | 11 |
| 隐私回填 | 6 |
| 本人昵称/头像与并发封禁保护 | 4 |

最终 `cargo check --all-targets` 通过（1m39s）。验证副本 src/migrations/tests 共 396 个文件及
Cargo.toml 与工作区逐字节一致，已删除的密码与示例认证模块在副本中也不存在。
存在仓库已有文档/unused dependency 警告；两仓库差异检查和 Casdoor user.go 格式检查通过。

可复现命令（需按 README 准备固定版本相邻依赖、flatc 和完成合表的专用测试库）：

```sh
# DATABASE_URL 用于 SQLx 编译；PRIVCHAT_TEST_DATABASE_URL 用于真库测试。
# PRIVCHAT_TEST_REDIS_URL 指向专用 Redis；请勿使用业务数据库。
cargo check --all-targets
cargo test --test casdoor_directory_db_test --test device_session_reactivate_test \
  --test entity_sync_version_db_test --test migration_runner_test \
  --test self_profile_update_db_test --test privacy_backfill_db_test \
  --test friend_sync_profile_freshness_db_test --test assistant_direct_test \
  -- --test-threads=1
# 20 项单测分别按这些模块过滤运行：
# auth::casdoor::tests, auth::token_issue_service::tests, infra::session_manager::tests,
# model::user::identity_tests, repository::user_repo::native_time_tests,
# rpc::account::profile::update::tests
cargo test --lib infra::session_manager::tests -- --test-threads=1
```

数据库测试覆盖助理投递、目录与令牌、设备恢复、实体版本、好友资料同步、迁移器、
隐私回填和本人昵称/头像更新。助理路径使用真实临时 Redis。
曾发现两个测试夹具仍使用旧列名/错误关系状态字段，已修正。新增并发测试在修复前真实复现
资料更新覆盖封禁状态的问题；修复为仅更新资料列，最终结果以修正后的复跑为准。

## 使用与边界

操作步骤及身份映射格式见 docs/CASDOOR_INTEGRATION.md，配置见 config.example.toml。
合表必须预先创建真实 Casdoor 用户并提供完整映射，停止两端写入后在事务内执行。
没有操作实际业务库，没有运行全部项目测试，也没有执行真实 Casdoor OAuth 客户端端到端联调、
Casdoor 全项目构建、Redis 双节点失效演练或百万并发压测。
临时 XORM 标签验证不能替代 Casdoor 全项目构建；功能回归不能作为容量承诺。
