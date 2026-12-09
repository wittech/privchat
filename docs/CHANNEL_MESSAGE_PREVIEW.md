# 会话列表消息摘要

`entity/sync_entities` 的 `channel` 响应现在由服务端提供
`last_msg_content` 与 `last_msg_timestamp`，无需逐会话读取历史消息。
时间是选中消息的 Unix 毫秒时间，无可展示消息时返回 `""` 和 `0`。

## 实现与范围

- 会话分页完成后只增加一次批量数据库查询。按 `(pts, message_id)` 倒序
  选取最后一条可展示消息，不依赖可能失效的 `last_message_id`。
- 文本和系统通知读取原文或 JSON 包装的字符串 `content`，整理空白为单行。
  不读取 `metadata`。媒体使用固定占位文案，未知类型使用展示文本或
  `[自定义消息]`。无正文的结构化系统事件不参与摘要。
- 撤回显示 `消息已撤回`，软删除、硬删除回退至上一条可展示消息。
  撤回的内部系统事件仍被排除。正文和时间来自同一条消息。
- 权限与现有历史消息接口一致：私聊核对双方 ID，群聊/房间核对有效成员。
  残留的 `user_channels` 记录不会向已退群用户泄露消息正文。
  当前历史消息接口没有按用户删除单条消息或按加入时间裁剪历史的查询规则；
  将来引入此类规则时，历史消息和摘要查询需一并调整。
- 消息写入、正文变更、撤回和删除通过数据库触发器在同一事务内推动会话版本。
  元数据单独变化不推动摘要版本。现有发送流程也可能更新会话，版本允许跳号。
  迁移会一次性推进已有会话版本，让已保存水位的客户端也能获取新摘要。

## 发布

先构建新二进制，通过项目现有 `privchat migrate` 流程应用
`009_channel_message_preview`，再启用新服务代码。不要修改已执行的基线迁移。
此迁移新增摘要转换函数、分区消息表上的部分索引和事务触发器；创建索引及
已有会话的版本更新需要在部署窗口评估耗时。代码依赖该迁移，不能只替换二进制。

本次未部署线上。数据库迁移及查询已在隔离 PGlite PostgreSQL 引擎验证，
仍需在目标 PostgreSQL 上完成真实数据执行计划、锁等待与响应时间验收。

## 多页同步约定

本次保留现有分页协议。完整刷新第一请求：

```json
{"entity_type":"channel","since_version":0,"limit":100}
```

当 `has_more=true`，保持这一轮初始 `since_version`，并将最后一个 item 的
`entity_id` 放入 `scope="cursor:<entity_id>"`。例如：

```json
{"entity_type":"channel","since_version":0,"scope":"cursor:12345","limit":100}
```

完成这一轮之后保存本轮最大的 `next_version`，用于下一轮增量同步。
增量多页请求同样保持该轮初始版本并推进会话 ID 游标。
只把每页 `next_version` 用作下一页 `since_version`，会遗漏跨页的同版本记录。
需求说明中的 Flutter 翻页描述需要按此约定核对；本仓库不包含该 Flutter 客户端。
分页期间并发修改排序键的漂移行为沿用原实现，不提供跨请求快照。

## 回归验证

隔离 SQL 验证（Node.js，依赖安装在临时目录即可）：

```text
npm install --prefix <临时目录> --no-audit --no-fund @electric-sql/pglite@0.6.2
node scripts/test-channel-preview.cjs <临时目录>/node_modules
```

脚本在内存数据库执行仓库迁移，读取生产 SQL，验证文本、通知、媒体、自定义、
技术事件、撤回、删除回退、权限、回滚、增量版本、106 个会话及同版本游标分页，
并检查摘要索引可被执行计划使用。它不连接外部数据库。

另有 Rust 服务级测试，在已完成迁移的专用测试库配置
`PRIVCHAT_TEST_DATABASE_URL` 后运行：

```text
cargo test --lib channel_preview_sync_tracks_message_lifecycle -- --ignored
```

该测试直接断言 `ChannelSyncPayload` 内容和时间以及撤回、删除后的增量结果。
当前开发环境没有 Rust 工具链，因此尚未执行 Rust 编译和该测试。
移动端已有内存消息的实时撤回/删除更新仍需客户端处理事件，本次覆盖重新查询列表。
