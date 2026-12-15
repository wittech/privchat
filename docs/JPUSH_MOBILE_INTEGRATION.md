# PrivChat 移动端极光离线推送对接文档

适用：Flutter Android / iOS；普通 IM 消息、自定义通知卡片和系统消息。
编写日期：2026-12-10。接口以当前仓库后端实现为准；需先部署包含 JPush Provider 和推送绑定修复的服务端版本。

本文可以直接交给移动端开发。后端部署说明见 [JPUSH_OFFLINE_PUSH.md](JPUSH_OFFLINE_PUSH.md)。当前后端改动尚需服务器编译、回归测试及真机联调验证；本文不代表已经完成上线验收。

## 1. 对接目标与分工

移动端获取极光 Registration ID，在 IM 登录成功后调用 `device/push/update`，由后端把当前登录用户、当前设备和 Registration ID 关联起来。发送方只需正常发 IM 消息，后端负责向极光发送离线通知。

| 角色 | 负责内容 |
| --- | --- |
| 移动端 | SDK 初始化、系统通知权限、获取 Registration ID、绑定上报、退出解绑、通知点击、恢复登录和消息同步 |
| 服务端 | 根据已认证用户保存绑定、离线推送调度、免打扰与预览控制、调用极光接口 |
| 极光控制台/应用发布负责人 | AppKey、包名/Bundle ID、Android 厂商通道、iOS APNs 认证材料及环境配置 |

本方案按 Registration ID 推送，**不要求调用极光 `setAlias(user_id)`**。只在极光设置别名不会建立后端设备绑定。

```text
极光 SDK 初始化 → 获取 Registration ID ─┐
                                     ├→ device/push/update → 后端保存绑定
IM 登录成功 → 当前用户、当前设备 UUID ──┘

收到 IM 消息 → 后端调度极光通知 → 手机系统展示
点击通知 → 恢复当前账号登录 → 同步会话/历史 → 打开消息
```

## 2. 开发前确认配置

| 配置/标识 | 由谁使用 | 说明 |
| --- | --- | --- |
| AppKey | App 和后端 | 同一环境必须使用同一个极光应用的 AppKey |
| MasterSecret | 仅后端 | 不写入 App、前端、客户端配置或日志 |
| Android applicationId / iOS Bundle ID | App、极光控制台 | 与实际安装包保持一致 |
| `privchat_messages` | Android、后端 | 示例系统通知渠道 ID，须与后端 `PUSH_JPUSH_ANDROID_CHANNEL_ID` 一致 |
| APNs 开发/生产环境 | iOS、后端 | 与实际签名及推送环境一致，后端由 `PUSH_JPUSH_APNS_PRODUCTION` 控制 |
| device_id | IM 客户端 | 与本次 IM 登录使用的设备 UUID 完全相同 |
| Registration ID | 极光 SDK 生成 | 上报到后端的 `push_token`；不是用户 ID、IM Token 或 AppKey |

注意区分三个“渠道”：Android NotificationChannel ID 用于系统展示；`JPUSH_CHANNEL` 是 SDK 分发渠道标识；通知 extras 中的 `channel_id` 是 IM 会话 ID。三者不能互换。

## 3. 接入极光 SDK

### 3.1 Flutter 公共步骤

1. 按项目锁定的 `jpush_flutter` 版本接入，记录插件和原生 SDK 版本。不要直接复制旧 README 中的依赖版本。
2. 在初始化前注册通知接收、通知点击和连接状态监听。初始化只做一次，避免页面重建时重复注册监听。
3. 按项目的用户授权流程完成 SDK 初始化和通知权限申请。
4. 初始化后获取非空 Registration ID；若首次返回空，等待 SDK 就绪/连接成功后再次获取，不能把空值当成绑定成功。
5. 冷启动时读取启动通知；热启动时处理通知点击回调，两者汇入同一处理函数并去重。

常见插件接口名包括 `addEventHandler`、`setup`、`getRegistrationID`、`onOpenNotification`、`getLaunchAppNotification`。具体参数、平台支持和回调格式以项目实际依赖版本为准。官方 API 建议先注册监听再初始化：[Flutter API 文档](https://github.com/jpush/jpush-flutter-plugin/blob/master/documents/APIs.md)。

### 3.2 Android

1. 在原生工程配置 AppKey、包名及插件要求的 Manifest/Gradle 项。
2. Android 8+ 创建 NotificationChannel，ID 与后端一致，例如 `privchat_messages`。渠道重要性、声音及用户系统设置会影响展示，不能只依赖 `push_sound`。
3. Android 13+ 处理通知运行时权限，并在用户从系统设置返回时重新读取权限状态。
4. 为目标机型接入极光聚合的厂商推送通道，完成控制台凭证、应用身份及客户端依赖配置。只获取到 Registration ID 不代表厂商通道已经接通。
5. 用真实发布配置和对应品牌手机验证进程退出后的通知展示及点击启动。

平台集成要求见 [极光 Android 集成指南](https://docs.jiguang.cn/jpush/client/Android/android_guide)。权限、通知渠道及厂商链路的排查顺序见 [极光推送排查](https://docs.jiguang.cn/jpush/practice/push_troubleshooting)。

### 3.3 iOS

1. 配置正确 Bundle ID、签名与 Push Notifications 能力，在极光控制台配置相应 APNs 认证材料。
2. 请求通知授权并完成 APNs 注册/极光 SDK 接入；普通通知展示不应依赖 Dart 在后台执行。
3. 上报极光 Registration ID，不能把原始 APNs device token 当作 `vendor=jpush` 的 token。
4. 与后端确认本次安装包所需 APNs 环境。分别测试开发包和实际发布/TestFlight 包。
5. 处理通知点击冷启动、前台展示策略及角标。同步后按真实未读数更新角标，不把推送角标当作最终未读真源。

SDK 原生配置以 [官方 Flutter 插件及其平台说明](https://github.com/jpush/jpush-flutter-plugin) 和项目锁定版本为准。

## 4. 登录成功后绑定设备

### 4.1 调用条件

以下条件同时满足才绑定：IM 已认证连接可调用 RPC；当前设备 UUID 已确定；已获取非空 Registration ID。

接口通过现有 IM SDK 的 RPC 通道调用。`device/push/update` 是 RPC 路由，**不是新增 HTTP URL**。以下 JSON 均为 RPC body/业务响应，不包含协议层封装；请求 ID、鉴权、错误码和超时处理使用现有 IM SDK。

### 4.2 请求

路由：`device/push/update`

```json
{
  "device_id": "e83cafd4-2e9e-41a5-bc7c-d7029bc1b9ba",
  "apns_armed": true,
  "vendor": "jpush",
  "push_token": "SDK返回的非空RegistrationID",
  "locale": "zh-CN",
  "push_sound": true
}
```

| 字段 | 必填 | 含义 |
| --- | --- | --- |
| `device_id` | 是 | 当前 IM 登录设备 UUID；不能传 Registration ID 或临时生成的新 UUID |
| `apns_armed` | 是 | 本设备是否允许服务端推送；Android 同样使用这个历史字段名 |
| `vendor` | 首次极光绑定必传 | 固定 `jpush`；已有绑定的部分更新可以省略 |
| `push_token` | 首次绑定、重新绑定、ID 变化时必传 | 极光 Registration ID；通道切换时也必须提供新 token |
| `locale` | 否 | 设备语言，如 `zh-CN`、`en`；建议上报 |
| `push_sound` | 否 | 本设备声音偏好；最终表现仍受系统设置影响 |

请求中不传 `user_id`。后端从认证会话获取当前用户，并检查 `device_id` 与登录设备一致。

示例业务响应：

```json
{
  "device_id": "e83cafd4-2e9e-41a5-bc7c-d7029bc1b9ba",
  "apns_armed": true,
  "user_push_enabled": true
}
```

只有收到成功响应才记录“本次会话已上报成功”。`user_push_enabled` 当前表示该用户已记录设备是否全部 armed，不表示本机通知权限、极光实际送达或全局免打扰状态；不要据此覆盖本机通知开关。

### 4.3 上报时机与重试

| 场景 | 操作 |
| --- | --- |
| IM 登录/重新认证连接成功 | 读取当前 Registration ID，完整上报一次 |
| SDK 先就绪、IM 尚未登录 | 暂存 Registration ID，等 IM 登录后上报 |
| IM 先登录、SDK 尚未就绪 | 等获得非空 Registration ID 后上报 |
| Registration ID 更新、重装、切换环境 | 完整上报当前值 |
| 通知权限或应用通知开关改变 | 更新 `apns_armed`，恢复允许时完整上报 |
| 语言/声音改变 | 上报对应字段，同时携带必填的 `device_id`、`apns_armed` |
| 请求超时/暂时断网 | 在当前账号会话中退避重试；重连后重新上报 |
| 参数错误/未认证 | 先修正设备 ID 或恢复认证，不无限重试同一个错误请求 |

建议以 `(环境, 登录会话代次, 用户, device_id, Registration ID, 通知开关, 语言, 声音)` 管理上报状态。相同会话内合并重复事件；每次重新登录/重新认证仍应同步一次。只缓存“这个 token 已经上传过”会漏掉账号切换。

### 4.4 Flutter 业务流程伪代码

下面只示意协调逻辑，`imRpc`、串行队列、会话快照和权限适配器需接入现有项目，不是可直接编译的 SDK 示例。

```text
SDK就绪 / IM认证成功 / 权限或偏好变化:
  放入同一串行任务队列
  读取当前会话快照（账号、会话代次、device_id）
  如果未登录：结束，等待下一次登录事件
  获取极光RegistrationID
  如果为空：等待SDK就绪后重试
  如果账号或会话代次已改变：丢弃本次任务
  使用该会话调用 imRpc("device/push/update", {
    device_id: 当前登录设备UUID,
    apns_armed: 系统允许通知 && 应用允许本机通知,
    vendor: "jpush",
    push_token: 当前RegistrationID,
    locale: 当前语言,
    push_sound: 用户声音偏好
  })
  如果成功且会话仍相同：记录同步完成
  如果暂时失败且会话仍相同：安排有限次数退避重试
```

## 5. 前后台、退出账号和切换账号

### 5.1 前后台切换

允许通知的已登录用户，前台和后台都保持 `apns_armed=true`。后端通过延迟窗口、送达/上线等事件取消不需要的通知。不要每次回到前台都置 false，也不要依赖“进程被杀前”再置 true，系统可能不给执行机会。

关闭 APP 进程、划掉最近任务，不等于退出账号。此时保留绑定，供离线通知使用。Android 系统“强行停止”与普通退出不同，不能承诺此状态下必达。

### 5.2 用户主动退出账号

在旧账号 IM 连接仍有效时调用：

```json
{
  "device_id": "e83cafd4-2e9e-41a5-bc7c-d7029bc1b9ba",
  "apns_armed": false
}
```

等待成功或短超时后，再完成退出、断开 IM、清理本地账号数据和旧通知。退出应与绑定上报串行，先停止旧账号的自动绑定/重试任务；否则后台任务可能在退出时又把开关改回 true。

设置 false 是禁用推送，不是删除 token；传空 `push_token` 也不是解绑操作。断网时无法保证服务端立即收到禁用请求，客户端应完成本地退出、丢弃旧待跳转事件，不宣称解绑已成功。已经提交给极光的通知不能靠修改本地绑定撤回。

### 5.3 A 账号切换到 B 账号

1. 停止并清空 A 的待绑定/重试任务，增加本地会话代次。
2. 尽力在 A 的有效连接上禁用设备推送，然后退出 A，清理旧通知和待跳转数据。
3. B 完成 IM 登录后，使用 B 的认证连接完整上报当前 Registration ID。
4. 即使 Registration ID 与 A 相同，也必须重新上报。后端事务会清除同设备或同通道同 token 的旧关联。
5. 旧账号的延迟任务不得在 B 登录后继续发送；不要使用没有账号/会话代次约束的全局重试队列。

## 6. 查询绑定与通知偏好

### 6.1 查询当前设备

路由：`device/push/status`。

```json
{
  "device_id": "e83cafd4-2e9e-41a5-bc7c-d7029bc1b9ba"
}
```

示例业务响应（`connected`、`platform` 以实际结果为准）：

```json
{
  "devices": [
    {
      "device_id": "e83cafd4-2e9e-41a5-bc7c-d7029bc1b9ba",
      "apns_armed": true,
      "connected": false,
      "platform": "android",
      "vendor": "jpush"
    }
  ],
  "user_push_enabled": true
}
```

验收检查目标设备的 `vendor=jpush`、`apns_armed=true`。该接口不返回 token，不能仅靠它证明 Registration ID 正确或通知已送达。查询时务必带设备 ID；当前“不带设备 ID”路径会过滤未 armed 的设备，不适合用来诊断已关闭通知的设备。

### 6.2 账号级预览与免打扰

`device/push/preference/get` 请求体为 `{}`，返回 `show_preview`、`global_mute`。

`device/push/preference/update` 示例：

```json
{
  "show_preview": false,
  "global_mute": false
}
```

两个字段至少传一个，只改哪个就传哪个；以返回的合并结果更新 UI。这是跨设备账号偏好，不等同于本设备 `apns_armed`。隐藏通知正文必须同步到后端，仅改客户端 UI 无法控制系统离线通知中的预览。

## 7. 通知点击与消息恢复

服务端使用极光 `notification`，由系统展示，不依赖 App 在后台收到自定义消息后自行弹通知。

2026-12-11 文案调整：允许预览时，系统通知标题显示发送账号名称，卡片正文显示“卡片标题：描述”。
例如“通知助手”／“快递已发货：您的包裹已交由韵达配送”。关闭预览仍显示通用提示。
这是后端生成文案的调整，移动端绑定接口及下列 extras 字段不变，无需为文案增加客户端拼接逻辑。

当前普通消息通知的业务 extras 示例：

```json
{
  "type": "new_message",
  "channel_id": "28",
  "channel_type": 1,
  "message_id": "123456789012345678",
  "sender_id": "1"
}
```

| 字段 | 类型 | 用途 |
| --- | --- | --- |
| `type` | string | 本流程处理 `new_message`；其它类型单独分发或退回通知列表 |
| `channel_id` | string | IM 会话 ID |
| `channel_type` | number | 当前约定：1 单聊，2 群聊 |
| `message_id` | string | IM 消息 ID，定位及去重 |
| `sender_id` | string | 发送者 ID，不是当前收件人 ID |

上述为逻辑 extras，不是 Flutter 回调的完整外层 Map。Android/iOS 和插件版本可能存在不同包装、JSON 字符串或对象形式；在适配层安全解析并统一为上述结构，解析失败时回到消息列表，不直接崩溃。ID 保持字符串，避免经过浮点数转换。

点击流程：

1. 冷启动通知和 `onOpenNotification` 共用入口，先缓存待处理事件，等待应用路由与 IM 就绪。
2. 若未登录，引导登录；不使用通知内容自动选择账号或恢复任何凭证。
3. 使用当前账号恢复 IM 认证、执行会话/历史同步，确认当前账号有权访问目标会话和消息。
4. 按 `channel_id`、`channel_type` 打开会话，能查到 `message_id` 时定位消息，否则展示会话并继续同步。
5. 无权访问、消息已删除或旧账号通知时，给出通用提示/返回消息列表，不展示缓存的其它账号正文。
6. 对同一次通知点击做去重，避免冷启动读取和事件回调导致重复跳转；账号切换后丢弃旧待处理事件。

extras 当前不含收件人 ID，也不含完整卡片。因此不能根据 `sender_id` 判断通知属于哪个登录账号；以当前认证账号的查询权限为准。不要因收到通知就把消息标为已读，按实际阅读行为走现有 IM 已读协议。

### 自定义卡片

通知只负责提醒和定位。点击后通过 IM 同步取得 `messageType=5` 消息，从 `metadata` 读取完整卡片；兼容对象及 JSON 字符串，并按 `bizType="notification_card"` 渲染。当前 JSON 消息封装应同时适配实际的 `content.metadata` 位置。

`items[].route` 是可选字段，没有 route 时只展示名称/值。卡片按钮路由来自消息卡片数据，不从极光 extras 中补造；先按 APP 平台选对应路由，再走应用既有的跳转校验流程。

前台 IM 收信与极光通知可能发生竞态，客户端应统一通知展示策略，避免收到系统通知后再无条件生成一条本地通知。离线通知不是可靠消息存储，消息列表、未读数和卡片内容以 IM 同步结果为准。

## 8. 联调与验收

先用极光控制台按该设备 Registration ID 定向发送测试通知，确认基础 SDK、权限和平台通道可用；再用 IM 正常发消息验证后端链路。控制台测试成功不能代替后端绑定验收。

| 用例 | 操作 | 预期 |
| --- | --- | --- |
| 首次登录 | SDK 与 IM 就绪后上报 | RPC 成功，状态查询为 jpush/armed |
| 时序颠倒 | 分别让 SDK、IM 先就绪 | 最终都完成绑定，空 Registration ID 不上报 |
| 进程退出 | 保持登录，退出进程后由另一个账号发消息 | 在支持的系统/厂商配置下显示通知 |
| 冷/热启动点击 | 分别在进程不存在/存在时点击 | 恢复会话、同步历史，只跳转一次 |
| 在线转离线 | 在线收一条后退出，原限流窗口内再发一条 | 前一条取消的推送不阻挡后一条离线通知 |
| 只改设置 | 不传 vendor/token，只改声音或开关 | 原 jpush 绑定保留 |
| 切换账号 | A→B，同一 Registration ID | A 关联失效，B 收到属于 B 的通知 |
| 退出与断网 | 验证正常退出及离线退出 | 正常退出禁用成功；失败有记录，旧重试不串到新账号 |
| 禁止通知/重新允许 | 在系统设置切换后返回 App | 开关状态同步，恢复允许后重新绑定 |
| 隐私及免打扰 | 隐藏预览、开启账号/会话免打扰 | 隐藏正文或不推送，符合对应设置 |
| 卡片 | 发 messageType=5，部分 item 无 route | 通知可点击，历史卡片完整且可正常渲染 |
| 平台环境 | Android 目标品牌、iOS 开发/发布包分别验证 | 权限、厂商/APNs 环境及冷启动均正确 |

联调普通消息时注意：当前后端同一用户/会话有去重窗口，默认 60 秒；不要把连续快速发送的每一条都必须出现独立通知作为验收条件。不同设备条件、限流、免打扰等也会影响结果。

## 9. 常见问题定位

| 现象 | 优先检查 |
| --- | --- |
| 有 Registration ID，但没有离线推送 | 是否已经在 IM 登录后成功调用绑定 RPC，而不是只获取了 ID 或设置了别名 |
| 绑定提示只能更新当前设备 | 请求 device_id 是否与 IM 认证设备 UUID 完全一致 |
| 查不到当前设备 | 是否调用了错误环境、未上报成功，或无 device_id 的查询过滤了禁用设备 |
| 前台正常，退出进程收不到 | Android 厂商通道、通知权限/渠道；iOS APNs 环境与凭证 |
| 后端显示 accepted，手机未展示 | 这是极光接受请求，不是展示回执；用极光 msg_id 查询送达，再查系统设置 |
| 刚切账号出现旧通知 | 区分“已提交/已展示的旧通知”与新推送；检查旧任务是否取消、B 是否完整重新绑定 |
| 点击只打开首页 | 冷启动事件是否缓存到登录和路由就绪，extras 是否解析成功 |
| 点击没有完整卡片 | 是否完成 IM 历史同步并解析 metadata；极光不携带完整卡片 |

联调记录建议包含环境、App/SDK 版本、机型系统、当前用户及 device_id、Registration ID 脱敏值、RPC 结果、消息 ID、时间及服务端极光 msg_id。不要在普通日志输出完整登录 Token、MasterSecret 或敏感通知正文。

当前后端推送意图/重试队列仍在内存，服务重启可能丢失该阶段通知；IM 消息持久化与补拉独立保留。系统强行停止、厂商限制或权限关闭也可能阻止通知到达。移动端每次登录/重连仍需执行既有消息同步，不依赖通知补齐消息。
