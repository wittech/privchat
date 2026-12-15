// Copyright 2024 Shanghai Boyu Information Technology Co., Ltd.
// https://privchat.dev
//
// Author: zoujiaqing <zoujiaqing@gmail.com>
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use crate::error::Result;
use crate::push::intent_state::IntentStateManager;
use crate::push::provider::{
    ApnsProvider, FcmProvider, HmsProvider, LenovoProvider, MeizuProvider, MockProvider,
    OppoProvider, PushProvider, VivoProvider, XiaomiProvider, ZteProvider,
};
use crate::push::types::{IntentStatus, PushIntent, PushTask, PushVendor};
use crate::repository::UserDeviceRepository;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// 推送并发上限。每条 intent 一个任务，但任务数必须有上界（STABILITY_SPEC 禁令 2）。
/// 64 是经验值：正常推送 <1s，64 并发足以支撑 PUSH_SPEC §12 的 10k msg/s 单机目标；
/// 满时 acquire 背压到上游 bounded channel（容量 1000），再由 planner try_send 降级。
const PUSH_MAX_CONCURRENT: usize = 64;

/// 单条 intent 处理的硬超时兜底。provider client 已有 15s 超时，not_before 等待 ≤2s
/// （PUSH_CANCEL_WINDOW_MS），外加设备查询/状态检查；30s 足够宽裕，又能确保任何
/// 未预见的挂起都不会让任务永久占用 permit。
const PUSH_INTENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 重试退避（PUSH_SPEC §10）：第 1 次 10s / 第 2 次 30s / 第 3 次 120s / 超过放弃。
/// 索引 = 已重试次数（intent.retry）：retry=0 首推失败 → 等 10s；retry=1 → 30s；retry=2 → 120s。
const RETRY_BACKOFF: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(10),
    std::time::Duration::from_secs(30),
    std::time::Duration::from_secs(120),
];

/// 任务结束时把 inflight 计数减回去并刷新 gauge。用 Drop 保证即使 process_intent
/// panic（tokio 会捕获任务 panic）计数也不会泄漏。
struct PushInflightGuard(Arc<AtomicUsize>);

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires isolated PRIVCHAT_TEST_REDIS_URL"]
    async fn push_admission_after_cancellation() {
        let redis = Arc::new(crate::infra::redis::RedisClient::new(&crate::config::RedisConfig {
            url: std::env::var("PRIVCHAT_TEST_REDIS_URL").expect("isolated test Redis required"),
            pool_size: 2, min_idle: 1, connection_timeout_secs: 5,
            command_timeout_ms: 1000, idle_timeout_secs: 30,
        }).await.unwrap());
        let state = Arc::new(IntentStateManager::new());
        let planner = Arc::new(crate::push::PushPlanner::with_state_manager(
            Some(redis.clone()), state.clone(),
        ));
        let (_, rx) = mpsc::channel(2);
        let mut worker = PushWorker::new(rx).with_admission(planner);
        worker.dispatcher.intent_state = Some(state.clone());
        let uid = (Uuid::new_v4().as_u128() as u64) & (i64::MAX as u64);
        let payload = crate::push::types::PushPayload {
            sender_name: None,
            r#type: "new_message".into(), conversation_id: 42, channel_type: 1,
            unread_total: 1, message_type: "text".into(), show_preview: false,
            message_id: 1, sender_id: 2, content_preview: String::new(),
        };
        let first = PushIntent::new(Uuid::new_v4().to_string(), 1, 42, uid,
            String::new(), 2, payload, 0, 0);
        state.register_intent(&first.intent_id, 1, uid).await;
        state.mark_cancelled_by_message_user(1, uid).await;
        worker.dispatcher.process_intent(first.clone()).await.unwrap();
        let dedup_key = format!("push:dedup:{uid}:42");
        let rate_key = format!("push:rate_limit:{uid}");
        assert!(!redis.exists(&dedup_key).await.unwrap());
        assert!(!redis.exists(&rate_key).await.unwrap());

        // 同一会话紧接着离线，不会被前一条取消的消息挡住。
        let mut next = first;
        next.intent_id = Uuid::new_v4().to_string();
        next.message_id = 2;
        next.payload.message_id = 2;
        state.register_intent(&next.intent_id, 2, uid).await;
        assert!(worker.dispatcher.admit_intent(&next).await);
        assert!(!worker.dispatcher.admit_intent(&next).await);
        next.retry = 1;
        assert!(worker.dispatcher.admit_intent(&next).await);
        assert_eq!(redis.get(&rate_key).await.unwrap().as_deref(), Some("1"));
        redis.del(&dedup_key).await.unwrap();
        redis.del(&rate_key).await.unwrap();
    }
}

impl Drop for PushInflightGuard {
    fn drop(&mut self) {
        let n = self.0.fetch_sub(1, Ordering::Relaxed) - 1;
        crate::infra::metrics::record_push_inflight(n);
    }
}

/// Push Worker（推送工作器）
///
/// 职责：
/// - 从内存队列接收 PushIntent
/// - 查询用户设备列表
/// - 展开 Intent 为设备级 PushTask
/// - 调用 Provider 发送推送
/// - 检查 Intent 状态（撤销/取消）
/// Worker 的无接收端部分：可 clone，供每条 intent 的独立任务持有。
///
/// 拆出来是因为每条 intent 都要先等到 not_before 才发，而 worker 主循环是串行消费的——
/// 在循环里等，一条 intent 就把整个队列堵住几秒。
pub struct PushWorker {
    receiver: mpsc::Receiver<PushIntent>,
    dispatcher: PushDispatcher,
}

#[derive(Clone)]
pub struct PushDispatcher {
    admission: Option<Arc<crate::push::PushPlanner>>,
    jpush_provider: Option<Arc<crate::push::provider::JpushProvider>>,
    mock_provider: Arc<MockProvider>,
    fcm_provider: Option<Arc<FcmProvider>>, // Phase 2: FCM Provider（可选）
    apns_provider: Option<Arc<ApnsProvider>>, // Phase 3: APNs Provider（可选）
    hms_provider: Option<Arc<HmsProvider>>, // HMS Provider（可选）
    honor_provider: Option<Arc<HmsProvider>>, // Honor 复用 HMS 协议
    xiaomi_provider: Option<Arc<XiaomiProvider>>,
    oppo_provider: Option<Arc<OppoProvider>>,
    vivo_provider: Option<Arc<VivoProvider>>,
    lenovo_provider: Option<Arc<LenovoProvider>>,
    zte_provider: Option<Arc<ZteProvider>>,
    meizu_provider: Option<Arc<MeizuProvider>>,
    device_repo: Option<Arc<UserDeviceRepository>>,
    intent_state: Option<Arc<IntentStateManager>>, // Phase 3: Intent 状态管理器
    /// 重试回投口（PUSH_SPEC §10）：与 planner 共用同一条 intent 通道。
    /// None = 未接线（单测/降级），失败即放弃，不重试。
    retry_tx: Option<mpsc::Sender<PushIntent>>,
    /// 单条推送最大重试次数（`push.max_retry`，默认 3）。
    max_retry: u32,
}

impl PushWorker {
    pub fn with_admission(mut self, planner: Arc<crate::push::PushPlanner>) -> Self {
        self.dispatcher.admission = Some(planner);
        self
    }

    pub fn with_jpush(mut self, provider: Option<Arc<crate::push::provider::JpushProvider>>) -> Self {
        self.dispatcher.jpush_provider = provider;
        self
    }

    pub fn new(receiver: mpsc::Receiver<PushIntent>) -> Self {
        Self {
            receiver,
            dispatcher: PushDispatcher {
            admission: None,
            jpush_provider: None,
            mock_provider: Arc::new(MockProvider),
            fcm_provider: None,
            apns_provider: None,
            hms_provider: None,
            honor_provider: None,
            xiaomi_provider: None,
            oppo_provider: None,
            vivo_provider: None,
            lenovo_provider: None,
            zte_provider: None,
            meizu_provider: None,
            device_repo: None,
            intent_state: None,
            retry_tx: None,
            max_retry: 3,
            },
        }
    }

    /// 创建带设备 Repository 的 Worker（Phase 2）
    pub fn with_device_repo(
        receiver: mpsc::Receiver<PushIntent>,
        device_repo: Arc<UserDeviceRepository>,
    ) -> Self {
        Self {
            receiver,
            dispatcher: PushDispatcher {
            admission: None,
            jpush_provider: None,
            mock_provider: Arc::new(MockProvider),
            fcm_provider: None,
            apns_provider: None,
            hms_provider: None,
            honor_provider: None,
            xiaomi_provider: None,
            oppo_provider: None,
            vivo_provider: None,
            lenovo_provider: None,
            zte_provider: None,
            meizu_provider: None,
            device_repo: Some(device_repo),
            intent_state: None,
            retry_tx: None,
            max_retry: 3,
            },
        }
    }

    /// 创建带 Provider 和状态管理器的 Worker（Phase 3）
    pub fn with_providers(
        receiver: mpsc::Receiver<PushIntent>,
        device_repo: Arc<UserDeviceRepository>,
        intent_state: Arc<IntentStateManager>,
        fcm_provider: Option<Arc<FcmProvider>>,
        apns_provider: Option<Arc<ApnsProvider>>,
        hms_provider: Option<Arc<HmsProvider>>,
        honor_provider: Option<Arc<HmsProvider>>,
        xiaomi_provider: Option<Arc<XiaomiProvider>>,
        oppo_provider: Option<Arc<OppoProvider>>,
        vivo_provider: Option<Arc<VivoProvider>>,
        lenovo_provider: Option<Arc<LenovoProvider>>,
        zte_provider: Option<Arc<ZteProvider>>,
        meizu_provider: Option<Arc<MeizuProvider>>,
    ) -> Self {
        Self {
            receiver,
            dispatcher: PushDispatcher {
            admission: None,
            jpush_provider: None,
            mock_provider: Arc::new(MockProvider),
            fcm_provider,
            apns_provider,
            hms_provider,
            honor_provider,
            xiaomi_provider,
            oppo_provider,
            vivo_provider,
            lenovo_provider,
            zte_provider,
            meizu_provider,
            device_repo: Some(device_repo),
            intent_state: Some(intent_state),
            retry_tx: None,
            max_retry: 3,
            },
        }
    }

    /// 接线重试回投口（PUSH_SPEC §10）。传入与 planner 共用的 intent sender 克隆，
    /// 失败时按 10s/30s/120s 退避重投。不调用则失败即放弃。
    pub fn with_retry(mut self, retry_tx: mpsc::Sender<PushIntent>, max_retry: u32) -> Self {
        self.dispatcher.retry_tx = Some(retry_tx);
        self.dispatcher.max_retry = max_retry;
        self
    }

    /// 启动 Worker，处理 Intent
    pub async fn start(&mut self) -> Result<()> {
        info!("[PUSH WORKER] Started");

        // 🔴 每条 intent 起一个任务，不能在循环里 await。
        //
        // 每条 intent 都要先等到 not_before（给送达回执/撤回留出取消窗口），串行等待会让
        // 一条消息把整个推送队列堵住几秒——高峰期就是全站推送停摆。
        //
        // 🔴 但任务数必须有上界（STABILITY_SPEC 禁令 2）。provider client 已配 15s 超时，
        // 但超时期间任务仍存活并占用资源；端点黑洞时逐条无界 spawn 会让挂起任务只增不减。
        // Semaphore 限并发，满时 acquire 自然背压到上游 bounded channel（容量 1000），
        // 再由 planner 的 try_send 走降级路径——和 offline_worker 同一套写法。
        let semaphore = Arc::new(tokio::sync::Semaphore::new(PUSH_MAX_CONCURRENT));
        let inflight = Arc::new(AtomicUsize::new(0));
        while let Some(intent) = self.receiver.recv().await {
            let dispatcher = self.dispatcher.clone();
            // 满时在这里等待，背压到 receiver（bounded 1000）→ planner try_send 降级。
            let permit = match semaphore.clone().acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    // semaphore 仅在 worker 关闭时 close；优雅退出消费循环。
                    info!("[PUSH WORKER] semaphore closed, 退出消费循环");
                    break;
                }
            };
            let inflight_task = inflight.clone();
            let n = inflight_task.fetch_add(1, Ordering::Relaxed) + 1;
            crate::infra::metrics::record_push_inflight(n);
            tokio::spawn(async move {
                // permit 与 inflight 计数移入任务，RAII 持有到任务结束才释放。
                let _permit = permit;
                let _guard = PushInflightGuard(inflight_task);
                // 外层硬超时兜底：process_intent 含 not_before 等待、设备查询、状态检查
                // 等多段 await，再兜一道确保任何未预见的挂起都不永久占用 permit。
                match tokio::time::timeout(PUSH_INTENT_TIMEOUT, dispatcher.process_intent(intent)).await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => error!("[PUSH WORKER] Failed to process intent: {}", e),
                    Err(_) => {
                        crate::infra::metrics::record_push_timeout();
                        error!(
                            "[PUSH WORKER] intent 处理超时（>{:?}），已放弃",
                            PUSH_INTENT_TIMEOUT
                        );
                    }
                }
            });
        }

        Ok(())
    }
}

impl PushDispatcher {
    async fn process_intent(&self, intent: PushIntent) -> Result<()> {
        info!(
            "[PUSH WORKER] Processing intent: intent_id={}, user_id={}, message_id={}",
            intent.intent_id, intent.user_id, intent.message_id
        );

        // 🔴 先等到 not_before，再检查状态——顺序不能反。
        //
        // 这几秒就是"让真实送达来取消推送"的窗口：等待期间收件人真收到了消息、
        // 或者发送者撤回了，下面的状态检查就会把这条 intent 拦掉。
        // 先检查后等待等于没等：检查那一刻回执还没到。
        let wait_ms = intent.not_before_ms - chrono::Utc::now().timestamp_millis();
        if wait_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(wait_ms as u64)).await;
        }

        // Phase 3: 检查 Intent 状态（撤销/取消）
        if let Some(intent_state) = &self.intent_state {
            if let Some(status) = intent_state.get_status(&intent.intent_id).await {
                match status {
                    IntentStatus::Revoked => {
                        info!(
                            "[PUSH WORKER] Intent {} is revoked, skipping",
                            intent.intent_id
                        );
                        return Ok(());
                    }
                    IntentStatus::Cancelled => {
                        info!(
                            "[PUSH WORKER] Intent {} is cancelled, skipping",
                            intent.intent_id
                        );
                        return Ok(());
                    }
                    IntentStatus::Pending | IntentStatus::Processing => {
                        // 继续处理
                    }
                    IntentStatus::Sent => {
                        warn!(
                            "[PUSH WORKER] Intent {} already sent, skipping",
                            intent.intent_id
                        );
                        return Ok(());
                    }
                }
            }
        }

        // ✨ Phase 3.5: 如果 Intent 指定了 device_id，直接使用该设备
        if !intent.device_id.is_empty() {
            // 设备级 Intent：查询单个设备
            if let Some(repo) = &self.device_repo {
                match repo.get_device(intent.user_id, &intent.device_id).await {
                    Ok(Some(device)) => {
                        // 检查设备是否有 push_token
                        if device.push_token.is_none() {
                            debug!(
                                "[PUSH WORKER] Device {} has no push_token, skipping",
                                intent.device_id
                            );
                            return Ok(());
                        }

                        // 生成 PushTask
                        // 设备级 intent 走 get_device，那条查询不带 apns_armed 过滤
                        // （它还要服务于"这台设备当前什么状态"的读取），所以在这里判。
                        if !device.apns_armed {
                            debug!(
                                "[PUSH WORKER] Device {} 未开启推送（apns_armed=false），跳过",
                                intent.device_id
                            );
                            return Ok(());
                        }
                        let Some(push_token) =
                            device.push_token.filter(|it| !it.trim().is_empty())
                        else {
                            debug!(
                                "[PUSH WORKER] Device {} 没有 push_token，跳过",
                                intent.device_id
                            );
                            return Ok(());
                        };
                        let task = PushTask {
                            task_id: Uuid::new_v4().to_string(),
                            intent_id: intent.intent_id.clone(),
                            user_id: intent.user_id,
                            device_id: device.device_id.clone(),
                            vendor: device.vendor.clone(),
                            push_token,
                            locale: device.locale.clone(),
                            push_sound: device.push_sound,
                            payload: intent.payload.clone(),
                        };

                        if !self.admit_intent(&intent).await {
                            return Ok(());
                        }

                        // 调用 Provider。失败时按退避重投——收敛到本台设备（device_id 非空，
                        // 重投走这条设备级分支），绝不重发同一 intent 里已成功的其它设备。
                        let result = self.process_single_task(&task).await;
                        if let Err(e) = &result {
                            self.schedule_retry(&intent, &task.device_id, e);
                        }
                        return result;
                    }
                    Ok(None) => {
                        debug!(
                            "[PUSH WORKER] Device {} not found, skipping",
                            intent.device_id
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        warn!(
                            "[PUSH WORKER] Failed to query device {}: {}",
                            intent.device_id, e
                        );
                        return Ok(());
                    }
                }
            } else {
                warn!("[PUSH WORKER] Device repository not configured, cannot process device-level intent");
                return Ok(());
            }
        }

        // 兼容旧逻辑：查询用户所有设备（如果 Intent 没有指定 device_id）
        let devices = if let Some(repo) = &self.device_repo {
            match repo.get_user_devices(intent.user_id).await {
                Ok(devices) => {
                    if devices.is_empty() {
                        debug!(
                            "[PUSH WORKER] User {} has no devices with push_token, skipping",
                            intent.user_id
                        );
                        return Ok(());
                    }
                    devices
                }
                Err(e) => {
                    warn!(
                        "[PUSH WORKER] Failed to query devices for user {}: {}, using mock",
                        intent.user_id, e
                    );
                    // 降级：使用 Mock Task
                    return self.process_mock_task(intent).await;
                }
            }
        } else {
            // 没有设备 Repository，使用 Mock
            debug!("[PUSH WORKER] Device repository not configured, using mock");
            return self.process_mock_task(intent).await;
        };

        if !self.admit_intent(&intent).await {
            return Ok(());
        }

        // 2. 为每个设备生成 PushTask
        let mut success_count = 0;
        let mut failed_count = 0;

        for device in devices {
            let task = PushTask {
                task_id: Uuid::new_v4().to_string(),
                intent_id: intent.intent_id.clone(),
                user_id: intent.user_id,
                device_id: device.device_id.clone(),
                vendor: device.vendor.clone(),
                // 空 token 发出去只会换来 provider 的 BadDeviceToken，白白占一次配额。
                push_token: match device.push_token.clone().filter(|it| !it.trim().is_empty()) {
                    Some(token) => token,
                    None => continue,
                },
                locale: device.locale.clone(),
                push_sound: device.push_sound,
                payload: intent.payload.clone(),
            };

            // 3. 根据 vendor 选择 Provider
            let Some(provider) = self.resolve_provider(&task.vendor) else {
                error!(
                    "[PUSH WORKER] {:?} provider 未配置，跳过 device={}（intent {}）",
                    task.vendor, task.device_id, intent.intent_id
                );
                failed_count += 1;
                continue;
            };

            if !self.task_binding_is_current(&task).await? {
                continue;
            }
            match provider.send(&task).await {
                Ok(_) => {
                    success_count += 1;
                    debug!("[PUSH WORKER] Task {} sent successfully", task.task_id);
                    // [TRACE] Node 3: push_sent
                    {
                        use crate::infra::delivery_trace::{global_trace_store, stages};
                        global_trace_store()
                            .record(
                                intent.message_id,
                                stages::PUSH_SENT,
                                format!("device={}", task.device_id),
                            )
                            .await;
                    }
                }
                Err(e) => {
                    failed_count += 1;
                    self.handle_invalid_token(&e, &task).await;
                    // 失败重投：收敛到本台设备，不重发本循环里已成功的其它设备。
                    self.schedule_retry(&intent, &task.device_id, &e);
                    error!("[PUSH WORKER] Failed to send task {}: {}", task.task_id, e);
                    // [TRACE] Node 4: push_failed
                    {
                        use crate::infra::delivery_trace::{global_trace_store, stages};
                        global_trace_store()
                            .record(
                                intent.message_id,
                                stages::PUSH_FAILED,
                                format!("device={} err={}", task.device_id, e),
                            )
                            .await;
                    }
                }
            }
        }

        info!(
            "[PUSH WORKER] Intent processed: intent_id={}, success={}, failed={}",
            intent.intent_id, success_count, failed_count
        );

        Ok(())
    }



    /// provider 说这个 token 已经死了 → 从库里清掉，别再对它重试。
    ///
    /// 只对 `PushTokenInvalid` 动手：网络抖动、限流、5xx 都不该导致用户丢掉推送能力。
    async fn handle_invalid_token(&self, error: &crate::error::ServerError, task: &PushTask) {
        if !matches!(error, crate::error::ServerError::PushTokenInvalid(_)) {
            return;
        }
        let Some(repo) = &self.device_repo else { return };
        if let Err(e) = repo
            .invalidate_push_token(task.user_id, &task.device_id, &task.push_token)
            .await
        {
            warn!("[PUSH WORKER] 清理失效 push token 失败: {}", e);
        }
    }

    /// 失败重试判定：`PushTokenInvalid`（token 已死，且已由 handle_invalid_token 清库）
    /// 以及参数/鉴权错误是永久失败，不重试；网络、超时、5xx 和限流允许退避重试。
    fn is_retryable(err: &crate::error::ServerError) -> bool {
        !matches!(err, crate::error::ServerError::PushTokenInvalid(_)
            | crate::error::ServerError::Validation(_)
            | crate::error::ServerError::BadRequest(_)
            | crate::error::ServerError::Unauthorized(_))
    }

    /// 退避重投（PUSH_SPEC §10）：把失败收敛到**单台设备**、retry+1，睡够退避时长后
    /// try_send 回同一条 intent 通道。
    ///
    /// 🔴 不在当前任务里 sleep：那会占着并发 permit 最长 120s，几条慢重试就能拖垮吞吐。
    /// 改由一个**不持 permit** 的轻量定时任务承担等待，到点再 try_send 回队列，重投时
    /// 重新走一遍 acquire——permit 只在真正发送时占用。
    /// 🔴 try_send（非阻塞）：队列满说明上游已积压，丢弃这条重试并告警，绝不无界堆积
    /// （STABILITY_SPEC 禁令 1/2）。退避与重试次数共同保证重投任务数量有界。
    fn schedule_retry(
        &self,
        intent: &PushIntent,
        device_id: &str,
        err: &crate::error::ServerError,
    ) {
        if !Self::is_retryable(err) {
            return;
        }
        let Some(tx) = &self.retry_tx else {
            return;
        };
        if intent.retry >= self.max_retry {
            warn!(
                "[PUSH WORKER] intent {} device {} 重试已达上限 {}，放弃: {}",
                intent.intent_id, device_id, self.max_retry, err
            );
            return;
        }
        let Some(backoff) = RETRY_BACKOFF.get(intent.retry as usize).copied() else {
            warn!(
                "[PUSH WORKER] intent {} retry={} 无对应退避档，放弃",
                intent.intent_id, intent.retry
            );
            return;
        };
        let next = intent.for_retry(device_id);
        let tx = tx.clone();
        let retry_no = next.retry;
        let intent_id = next.intent_id.clone();
        let device = device_id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(backoff).await;
            match tx.try_send(next) {
                Ok(()) => debug!(
                    "[PUSH WORKER] 重投 intent {intent_id} device {device}（第 {retry_no} 次，退避 {backoff:?}）"
                ),
                Err(e) => warn!(
                    "[PUSH WORKER] 重投失败 intent {intent_id} device {device}（第 {retry_no} 次）: {e}"
                ),
            }
        });
    }

    /// vendor → provider。**没配就是没配**：返回 None，由调用方计入失败并留日志。
    ///
    /// 这里以前会在 provider 缺失时退回 MockProvider，于是 push_sent 照常打印、
    /// trace 照常记成功，而手机上什么都没有——排查时先看到的是一串"发送成功"。
    /// 假成功比不发更贵。
    async fn admit_intent(&self, intent: &PushIntent) -> bool {
        // 查询设备期间也可能收到送达/撤回事件，在占用额度前再检查一次。
        if let Some(state) = &self.intent_state {
            if matches!(state.get_status(&intent.intent_id).await,
                Some(IntentStatus::Cancelled | IntentStatus::Revoked | IntentStatus::Sent)) {
                return false;
            }
        }
        // 重试复用首次发送的准入，不能被自己的去重键拦住，也不重复计费。
        if intent.retry > 0 || intent.payload.r#type != "new_message" {
            return true;
        }
        match &self.admission {
            Some(planner) => planner.admission_allowed(intent.user_id, intent.conversation_id).await,
            None => true,
        }
    }

    fn resolve_provider(&self, vendor: &PushVendor) -> Option<Arc<dyn PushProvider>> {
        match vendor {
            PushVendor::Jpush => self.jpush_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Fcm => self.fcm_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Apns => self.apns_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Hms => self.hms_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            // Honor 复用 HMS 协议：优先用独立凭证，没有就退回 HMS 凭证。
            PushVendor::Honor => self
                .honor_provider
                .clone()
                .or_else(|| self.hms_provider.clone())
                .map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Xiaomi => self.xiaomi_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Oppo => self.oppo_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Vivo => self.vivo_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Lenovo => self.lenovo_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Zte => self.zte_provider.clone().map(|p| p as Arc<dyn PushProvider>),
            PushVendor::Meizu => self.meizu_provider.clone().map(|p| p as Arc<dyn PushProvider>),
        }
    }

    /// ✨ Phase 3.5: 处理单个 Task（设备级 Intent）
    async fn process_single_task(&self, task: &PushTask) -> Result<()> {
        if !self.task_binding_is_current(task).await? {
            return Ok(());
        }
        // 根据 vendor 选择 Provider
        let Some(provider) = self.resolve_provider(&task.vendor) else {
            error!(
                "[PUSH WORKER] {:?} provider 未配置，task {} 未发送（device={}）",
                task.vendor, task.task_id, task.device_id
            );
            return Err(crate::error::ServerError::Internal(format!(
                "push provider not configured for vendor {:?}",
                task.vendor
            )));
        };

        match provider.send(task).await {
            Ok(_) => {
                info!(
                    "[PUSH WORKER] Device-level task {} sent successfully",
                    task.task_id
                );
                // [TRACE] Node 3: push_sent (device-level)
                {
                    use crate::infra::delivery_trace::{global_trace_store, stages};
                    global_trace_store()
                        .record(
                            task.payload.message_id,
                            stages::PUSH_SENT,
                            format!("device={}", task.device_id),
                        )
                        .await;
                }
                Ok(())
            }
            Err(e) => {
                error!(
                    "[PUSH WORKER] Failed to send device-level task {}: {}",
                    task.task_id, e
                );
                self.handle_invalid_token(&e, task).await;
                // [TRACE] Node 4: push_failed (device-level)
                {
                    use crate::infra::delivery_trace::{global_trace_store, stages};
                    global_trace_store()
                        .record(
                            task.payload.message_id,
                            stages::PUSH_FAILED,
                            format!("device={} err={}", task.device_id, e),
                        )
                        .await;
                }
                Err(e)
            }
        }
    }

    async fn task_binding_is_current(&self, task: &PushTask) -> Result<bool> {
        let Some(repo) = &self.device_repo else { return Ok(false) };
        let current = repo.get_device(task.user_id, &task.device_id).await?;
        Ok(current.is_some_and(|device| device.apns_armed
            && device.vendor == task.vendor
            && device.push_token.as_deref() == Some(task.push_token.as_str())))
    }

    /// 设备仓库不可用时的处理。
    ///
    /// 以前这里会伪造一条 `mock_device` 任务发给 MockProvider 并返回成功——数据库抖一下，
    /// 日志就多一条"推送成功"，而那条消息谁也没收到。查不到设备就是发不出去，如实报错。
    async fn process_mock_task(&self, intent: PushIntent) -> Result<()> {
        error!(
            "[PUSH WORKER] 设备仓库不可用，intent {} (user={}) 未推送",
            intent.intent_id, intent.user_id
        );
        Err(crate::error::ServerError::Internal(
            "device repository unavailable, push not sent".to_string(),
        ))
    }
}
