# 外部系统发送通知卡片

`POST /api/service/messages/send-custom`

请求头：`Content-Type: application/json`、`X-Service-Key: <现有服务密钥>`。
本接口只供受信任的外部业务服务调用；发送者和接收者均由请求指定。
使用已有服务密钥鉴权，不使用用户 access token，也不默认使用系统账号。

## 请求

```json
{
  "sender_id": 1,
  "receiver_id": 100000044,
  "content": "党务活动：您有一条新通知",
  "metadata": {
    "bizType": "notification_card",
    "source": {"logo": "", "name": "党务活动"},
    "time": 154562646656,
    "image": "",
    "title": "活动通知",
    "description": "请及时查看",
    "items": [
      {
        "name": "交易对象",
        "value": "余额宝",
        "route": {
          "name": "去领取",
          "color": "#fff",
          "routeType": ["APP", "PC", "MINAPP", "ADMIN"],
          "platformRoutes": [
            {"type": "APP", "route": "https://example.com/app/activity/123"},
            {"type": "PC", "route": "https://example.com/activity/123"}
          ]
        }
      }
    ],
    "routes": [
      {
        "name": "去领取",
        "color": "#fff",
        "routeType": ["APP", "PC", "MINAPP", "ADMIN"],
        "platformRoutes": [
          {"type": "APP", "route": "https://example.com/app/activity/123"},
          {"type": "PC", "route": "https://example.com/activity/123"}
        ]
      }
    ]
  }
}
```

- `sender_id`、`receiver_id`：必须是不同的、存在且未禁用/删除的 IM 用户 ID。
  支持普通用户、系统用户、机器人；助手身份继续使用专用助手发送流程。
- `metadata`：必填，支持对象或包含同一对象的 JSON 字符串，入库统一为对象。
  卡片字段严格使用上面的名称与类型，除 `items[].route` 外均必填，不添加 `schema_version`。
  `items`、`routes` 可为空数组；每个 item 的 `route` 可省略或传 `null`，表示纯展示行。
  提供非空 `route` 时必须为完整按钮对象，不能传空对象或空字符串。
- `bizType` 必须为 `notification_card`，不是 `biz_type`。
- `time` 为非负整数毫秒时间，保留调用方原值；服务端发送时间另外返回为 `created_at`。
- `content` 可选，空白或缺省时依次使用 `title`、`description`、`[通知]`。
  卡片 JSON 不会拼进正文。会话列表显示该摘要。
- `routeType` 只允许 APP、PC、MINAPP、ADMIN，不允许重复；每个平台地址最多一条，
  地址的 type 必须在 routeType 中声明。允许声明四个平台但只提供 APP/PC 地址。
  客户端缺少当前平台地址时不执行跳转；服务端不访问这些地址。
- metadata 最大 64 KiB，content 最大 4096 UTF-8 字节。

服务端创建或复用发送者和接收者的私聊会话，以 `messageType=5` 发送；名称和头像
仍由会话双方身份决定，`source` 只用于卡片展示。

## 响应

沿用项目 `ApiEnvelope` 包装，业务数据包含：

```json
{
  "success": true,
  "sender_id": 1,
  "receiver_id": 100000044,
  "channel_id": 123,
  "message_id": 456,
  "created_at": 1796716800000,
  "message_type": 5
}
```

成功表示消息已经提交并进入投递流程，不代表对方已经收到或已读。
接口没有外部请求幂等键；重复调用会发送多条消息，超时重试需由业务方评估。
当前 System 类型的未读计数行为沿用原发送服务。

## 传输与兼容范围

消息表的 metadata、持久化 commit 的 `content.metadata`、同步缓存和现有新消息
JSON 推送均保留卡片。离线投递和重试从同一 commit 构建 JSON 推送；历史接口读取
消息表 metadata。客户端从 messageType=5 的 JSON envelope.metadata 读取卡片。

当前协议库的强类型 FlatBuffers System metadata 不支持任意 JSON，本次没有修改
该二进制协议。同步响应同时带有 `canonical_event` 和 legacy `content`；客户端若
只读取 canonical_event 并丢弃 legacy metadata，仍需适配读取 `content.metadata`，
否则卡片不会进入客户端模型。不能将本次修改理解成所有旧 SDK 自动支持卡片。

## 发布与检查

本功能不新增数据库迁移、不修改外部协议依赖。需一起上传并重新编译：

- `src/http/routes/admin.rs`
- `src/service/notification_card.rs`
- `src/service/mod.rs`
- `src/service/message_service.rs`
- `src/repository/message_repo.rs`
- `src/service/committed_timeline_delivery_service.rs`

```bash
cargo test --lib notification_card
cargo build --release --bin privchat
```

测试覆盖对象/字符串解析、字段契约、平台重复、摘要生成以及有/无 canonical event
的 JSON 推送。当前开发环境无 Rust 工具链，尚未执行以上 Rust 测试和编译。
上线后需使用测试账号验证 HTTP 鉴权、在线接收、离线重连和历史回看。
本次开发没有向真实用户发送测试卡片。
