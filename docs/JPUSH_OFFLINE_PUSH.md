# 极光离线通知推送

移动端开发请使用 [移动端极光离线推送对接文档](JPUSH_MOBILE_INTEGRATION.md)，包含绑定接口、账号切换、通知点击及验收步骤。

本次加入 JPush REST v3 Provider，复用设备推送注册、免打扰/隐私预览、限流、延迟取消
和有限次数重试。不会向极光发送完整通知卡片，只发送通知文案和消息/会话定位信息。
通知点击后由 App 恢复登录并从 IM 补拉消息及卡片。

## 通知展示文案（2026-12-11）

允许消息预览时，标题取发送账号的 `display_name`，为空则取 `name`；名称不可用时才回退“新消息”。
普通文字正文显示文字摘要；`bizType=notification_card` 的卡片正文显示 `title：description`，
只有其中一个非空时只显示该项，两者相同时不重复。卡片 metadata 支持对象和 JSON 字符串。
示例：标题“通知助手”，正文“快递已发货：您的包裹已交由韵达配送”。
账号实际名称须由用户资料维护，本次不会把 `user_id=1` 强制改名，也不使用外部卡片的 source.name 冒充发送账号名称。

正文最多保留 200 个字符加省略号，标题最多 64 个字符加省略号。图片、文件等仍显示类型摘要。
关闭预览时标题和正文均保持通用文案，不向极光发送发送者名称或卡片内容。extras 中消息定位字段不变。

该文案改动涉及 `src/push/types.rs`、`src/push/planner.rs`、`src/repository/user_device_repo.rs`、
`src/service/committed_timeline_delivery_service.rs`；测试构造同步修改了 `src/push/worker.rs` 和
`src/push/provider/{jpush,apns,fcm}.rs`。部署时一起上传并重新编译。
增加的测试可运行 `cargo test --lib notification_preview_tests` 与 `cargo test --lib push::provider::jpush`。
当前本机无 Rust 工具链，测试尚未执行，需在构建环境验证。

## 服务端配置

在部署使用的 `.env` 中配置（Compose 已使用 `env_file: .env`）：

```dotenv
PUSH_ENABLED=true
PUSH_JPUSH_ENABLED=true
PUSH_JPUSH_APP_KEY=你的极光AppKey
PUSH_JPUSH_MASTER_SECRET=你的极光MasterSecret
PUSH_JPUSH_APNS_PRODUCTION=true
PUSH_JPUSH_ANDROID_CHANNEL_ID=privchat_messages
```

MasterSecret 仅存放在服务端，不能交给 App 或写入前端源码。修改环境变量后重建容器，
单纯重启旧容器不一定更新其环境。不要在日志或工单中粘贴真实密钥。

TOML 同样支持：

```toml
[push.jpush]
enabled = true
# app_key/master_secret 推荐由环境变量注入
apns_production = true
time_to_live = 86400
android_channel_id = "privchat_messages"
```

推送总开关 `[push].enabled` 也需开启。环境变量覆盖 TOML。
`time_to_live` 为极光离线保存秒数，范围 0..864000，默认 86400。
启用极光但未设置凭证时启动失败，避免静默假成功。当前实现使用国内端点
`https://api.jpush.cn/v3/push`，不适用于其他区域应用端点。

## App 配合

1. 集成极光 SDK，与后端使用同一 AppKey。
2. 获取通知权限。Android 8+ 创建与配置一致的 NotificationChannel；Android 13+
   需要通知运行时权限。Android 通道自身的声音/重要性也影响通知表现。
3. **Android 需配置极光聚合的对应手机厂商通道**（华为、小米、OPPO、vivo 等），
   包括极光控制台凭证和 App 厂商 SDK。仅靠极光自建长连接，App 被杀后不能保证及时到达。
4. iOS 在极光配置 APNs 认证材料、正确 Bundle ID，生产/开发环境与
   `apns_production` 对应。
5. 登录 IM 后通过已有二进制 RPC `device/push/update` 上报：

```json
{
  "device_id": "登录时使用的同一设备UUID",
  "apns_armed": true,
  "vendor": "jpush",
  "push_token": "极光SDK返回的RegistrationID",
  "locale": "zh-CN",
  "push_sound": true
}
```

`apns_armed` 是历史字段名，Android 极光同样需要设为 true。
`push_token` 填极光 Registration ID，不是 IM Token、AppKey 或厂商原始 token。
Registration ID 更新、重装和重新登录后重新上报。
用户允许通知时保持注册有效，不要依赖 App 被杀前执行一次“进入后台”RPC。
主动退出账号/关闭通知时设 `apns_armed=false`；关闭进程与退出账号是不同操作。
每个用户/设备当前选择一个 vendor；使用极光时不要再把它覆盖成 `fcm` 或 `apns`。

通知 extras 包含 `type`、`channel_id`、`channel_type`、`message_id`、`sender_id`，
ID 为字符串以避免精度损失。客户端需要实现冷启动和热启动的通知点击处理。
这些 extras 不包含卡片正文或登录凭证，不能代替鉴权和历史查询。

## 发送链路与边界

- 在持久化投递服务中统一发布推送事件，覆盖客户端发信、HTTP 自定义卡片、系统通知
  和 sync/submit。原客户端 handler 的重复发布已移除。
- 延迟推送后复用原有送达取消、设备上线取消、撤回取消、用户及会话免打扰机制。
- 用极光 `notification` 下发可由系统展示的通知，而非依赖 App 进程消费的自定义消息。
- HTTP 429/5xx、网络故障允许现有 10/30/120 秒退避重试；参数/鉴权错误不重试。
  极光 1011 可能是 AppKey/目标不匹配，不能据此删除 Registration ID。
- 极光返回成功只代表服务接受请求，不等于设备已展示。系统禁用通知、强制停止、厂商
  通道或配额问题仍可能阻止送达。
- IM 消息和投递 outbox 已持久化，离线消息仍可补拉。本项目现有 push intent/重试队列
  为内存队列；服务器在该阶段崩溃可能丢失通知请求，本次未改成持久化通知任务队列，
  不承诺跨进程重启的通知必达，也不承诺只送一次。
- 本次只接入普通消息通知，不扩展独立的音视频通话来电推送协议。

## 发布文件与验证

本次无需数据库迁移。需一起上传以下代码并重新构建镜像：

- `src/config.rs`、`src/server.rs`
- `src/push/types.rs`、`src/push/worker.rs`
- `src/push/planner.rs`、`src/repository/user_device_repo.rs`
- `src/push/provider/mod.rs`、`src/push/provider/jpush.rs`
- `src/service/committed_timeline_delivery_service.rs`
- `src/handler/send_message_handler.rs`
- `src/rpc/device/push/update.rs`

配置参考 `.env.example` 和 `config.toml`。不要把示例占位值当成真实凭证。

```bash
cargo test --lib jpush
cargo test --lib push_admission_after_cancellation -- --ignored
cargo check --all-targets
cargo build --release --bin privchat
```

新增测试覆盖 TOML 配置读取、密钥 Debug 脱敏、通知 payload、预览隐私及错误分类。
绑定回归测试使用 `PRIVCHAT_TEST_DATABASE_URL` 指向测试 PostgreSQL，通过临时表验证账号切换与部分更新。
限流回归测试需要 `PRIVCHAT_TEST_REDIS_URL` 指向隔离的测试 Redis。
当前开发机无 Rust 工具链，未执行编译和 Rust 测试，也未向极光发起真实推送。

联调顺序：

1. 确认 `device/push/status` 返回 vendor=jpush、apns_armed=true。
2. 保持账号登录，关闭 App 进程，从另一个账号或 HTTP 接口发送消息。
3. 查 `JPush accepted notification` 的 msg_id；在极光控制台用 msg_id + Registration ID
   查询厂商接收/送达情况。不要仅凭 HTTP 200 判断到达。
4. 验证点击冷启动进入正确会话、卡片历史完整、关闭预览不泄露正文、免打扰不推送。
5. 测试无效凭证不清设备 token、限流重试、APNs 环境及 Android 厂商通道。
6. 同一手机从 A 切换到 B，确认 A 的设备 token 被清空；B 只更新声音/通知开关、不传 vendor 时仍保持 jpush。
7. A 在线收到消息后立即退出，再在原限流窗口内发新消息，确认该条离线通知可正常发出。

绑定只允许更新当前 RPC 登录设备。服务端事务会解除同设备、或同通道同 token 的旧关联；
未传 vendor 时保留已有通道，切换通道必须同时传新 token。历史重复关联在客户端重新上报后清理。
发送前会复查绑定，但已经提交到极光的通知无法通过修改本地绑定撤回。
限流在取消窗口之后按发送尝试计数，重试不重复占额度；provider 失败仍会占用该次额度。

参考：[极光 Push API](https://docs.jiguang.cn/jpush/server/push/rest_api_v3_push)、
[极光技术与排查 FAQ](https://docs.jiguang.cn/jpush/faq/tech_faq)。
