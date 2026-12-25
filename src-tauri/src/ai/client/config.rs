use super::*;

/// 默认连接超时时间（毫秒）
const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;

/// 默认流式读取空闲超时时间（毫秒）
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 30_000;

/// 默认模型名称
const DEFAULT_MODEL: &str = "gpt-4o-mini";

/// 默认 OpenAI 兼容服务 Base URL
const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// 默认系统钥匙串账号名
const DEFAULT_KEYCHAIN_ACCOUNT: &str = "default";

/// 默认系统提示词
const DEFAULT_SYSTEM_PROMPT: &str = "You are an expert software engineer. Write a concise, accurate Git commit message based strictly on the provided staged diff. Output only the commit message with a clear subject line and an optional blank line followed by a structured body.";

/// 单次网络/通道轮询间隔（兼顾毫秒级取消响应与低 CPU 占用）
pub(super) const POLL_SLICE: Duration = Duration::from_millis(25);

/// 异步端非阻塞消费有界同步通道时的空转退避步长
pub(super) const ASYNC_RECV_POLL_SLICE: Duration = Duration::from_millis(5);

/// 有界传输通道背压重试步长
pub(super) const BACKPRESSURE_RETRY_SLICE: Duration = Duration::from_millis(2);

/// TCP 建连阶段短步长递增退避序列（毫秒），保障无孤儿线程且可及时取消
pub(super) const CONNECT_STEP_MS: &[u64] = &[50, 100, 150, 200, 250];

/// HTTP 响应头允许的最大字节数（64 KiB）
pub(super) const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// 非 2xx HTTP 响应体用于诊断提取的最大字节数（8 KiB）
pub(super) const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// 写入错误详情摘要的最大字符数
pub(super) const MAX_ERROR_EXCERPT_CHARS: usize = 512;

/// 读取非 2xx 响应体的有界等待上限
pub(super) const ERROR_BODY_READ_CAP: Duration = Duration::from_millis(300);

/// SSE 单行缓冲硬上限（256 KiB）
pub(super) const MAX_SSE_LINE_BYTES: usize = 256 * 1024;

/// SSE 单事件缓冲硬上限（512 KiB）
pub(super) const MAX_SSE_EVENT_BYTES: usize = 512 * 1024;

/// 流式响应累计正文硬上限（2 MiB）
pub(super) const MAX_ACCUMULATED_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// 传输事件有界通道容量（实施背压，防止慢消费者内存膨胀）
pub(super) const TRANSPORT_CHANNEL_CAPACITY: usize = 64;

/// 终态原子状态机：运行中
const STREAM_STATE_RUNNING: u8 = 0;

/// 终态原子状态机：已裁决终态归属，正在提交终态帧
const STREAM_STATE_FINALIZING: u8 = 1;

/// 终态原子状态机：终态已提交且不可逆
pub(super) const STREAM_STATE_TERMINAL: u8 = 2;

/// 跨分片响应流检测到当前 API 密钥回传时的固定脱敏错误消息
pub(super) const SECRET_LEAK_BLOCKED_MESSAGE: &str =
    "检测到 AI 响应流包含当前 API 密钥，已立即中止传输并拦截输出";

/// OpenAI 兼容客户端配置
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiClientConfig {
    pub base_url: String,
    pub model: String,
    pub system_prompt: String,
    pub connect_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    pub keychain_account: String,
    /// 是否显式允许向非回环远程地址使用明文 `http://`（默认 `false`，强制远程走 `https://`）
    pub allow_insecure_remote_http: bool,
}

impl Default for AiClientConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            idle_timeout_ms: DEFAULT_IDLE_TIMEOUT_MS,
            keychain_account: DEFAULT_KEYCHAIN_ACCOUNT.to_string(),
            allow_insecure_remote_http: false,
        }
    }
}

impl AiClientConfig {
    /// 校验客户端配置（Base URL 安全策略、模型名、超时阈值与钥匙串账号名）
    pub fn validate(&self) -> Result<(), AppError> {
        let _ = parse_and_normalize_endpoint(&self.base_url, self.allow_insecure_remote_http)?;

        let model = self.model.trim();
        if model.is_empty() {
            return Err(AppError::invalid_input("AI 模型名称不能为空"));
        }
        if model.chars().any(char::is_control) {
            return Err(AppError::invalid_input("AI 模型名称不能包含控制字符"));
        }

        if self.system_prompt.contains('\0') {
            return Err(AppError::invalid_input("AI 系统提示词不能包含 NUL 字符"));
        }

        if self.connect_timeout_ms == 0 {
            return Err(AppError::invalid_input("AI 连接超时时间必须大于 0 毫秒"));
        }
        if self.idle_timeout_ms == 0 {
            return Err(AppError::invalid_input(
                "AI 流式空闲超时时间必须大于 0 毫秒",
            ));
        }

        let _ = normalize_account_name(&self.keychain_account)?;
        Ok(())
    }
}

/// 单次 AI 流式生成任务的冻结身份信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiStreamIdentity {
    pub request_id: String,
    pub operation_id: String,
    pub repo_id: String,
    pub index_version: u64,
    pub draft_revision: u64,
}

/// 可克隆的线程安全取消句柄与单一 `AtomicU8` 终态裁决状态机（`Running=0 / Finalizing=1 / Terminal=2`）
#[derive(Debug, Clone)]
pub struct AiCancelHandle {
    state: Arc<AtomicU8>,
    cancelled: Arc<AtomicBool>,
}

impl Default for AiCancelHandle {
    fn default() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(STREAM_STATE_RUNNING)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl AiCancelHandle {
    /// 创建处于 `Running(0)` 初始状态的新取消句柄
    pub fn new() -> Self {
        Self::default()
    }

    /// 触发取消（幂等操作；通过 `compare_exchange(Running -> Finalizing)` 与完成/失败路径原子裁决）
    pub fn cancel(&self) {
        let _ = self.try_cancel();
    }

    /// 尝试原子夺取取消终态权；
    /// 返回 `true` 表示取消已获胜（含重复调用），返回 `false` 表示完成/失败已先一步进入终态
    pub fn try_cancel(&self) -> bool {
        if self
            .state
            .compare_exchange(
                STREAM_STATE_RUNNING,
                STREAM_STATE_FINALIZING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            self.cancelled.store(true, Ordering::SeqCst);
            return true;
        }
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 查询当前是否已由取消路径赢得终态裁决
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 在 Runner 尚未发起终态裁决前检测外部取消是否已原子夺取状态机
    pub(super) fn has_cancel_won(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.state.load(Ordering::SeqCst) != STREAM_STATE_RUNNING
    }

    /// 由 Runner 原子竞争 `Running(0) -> Finalizing(1)` 以裁决 `Completed` 或 `Failed`
    pub(super) fn try_claim_terminal_for_runner(&self) -> Result<(), u8> {
        self.state
            .compare_exchange(
                STREAM_STATE_RUNNING,
                STREAM_STATE_FINALIZING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .map(|_| ())
    }

    /// 将取消获胜路径规范推进至不可逆 `Terminal(2)` 并确保 `cancelled` 标志为真
    pub(super) fn commit_cancelled_terminal(&self) {
        let _ = self.state.compare_exchange(
            STREAM_STATE_RUNNING,
            STREAM_STATE_FINALIZING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        self.cancelled.store(true, Ordering::SeqCst);
        self.state.store(STREAM_STATE_TERMINAL, Ordering::SeqCst);
    }

    /// 将已进入 `Finalizing(1)` 的终态提交为不可逆 `Terminal(2)`
    pub(super) fn mark_terminal(&self) {
        self.state.store(STREAM_STATE_TERMINAL, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn state_code(&self) -> u8 {
        self.state.load(Ordering::SeqCst)
    }
}

/// 解析后的结构化 Commit Message（标题行 + 正文段落）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiParsedCommitMessage {
    pub subject: String,
    pub body: String,
}

/// AI 流式生成成功返回结果（含完整原始文本、结构化拆分与唯一 `Completed` 终态帧）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiGenerationResult {
    pub raw_text: String,
    pub parsed: AiParsedCommitMessage,
    pub terminal_frame: IpcStreamFrame,
}

/// 按 `request_id` 管理进行中流式生成会话的线程安全取消注册表
#[derive(Debug, Default, Clone)]
pub struct AiStreamSessionRegistry {
    sessions: Arc<Mutex<HashMap<String, AiCancelHandle>>>,
}

impl AiStreamSessionRegistry {
    /// 创建空的流式会话注册表
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册新的活动流式会话句柄（拒绝空 ID 与重复注册）
    pub fn register(
        &self,
        request_id: impl Into<String>,
        handle: AiCancelHandle,
    ) -> Result<(), AppError> {
        let id = request_id.into();
        if id.trim().is_empty() {
            return Err(AppError::invalid_input("AI 流式会话 request_id 不能为空"));
        }
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(&id) {
            return Err(AppError::invalid_input(format!(
                "AI 流式会话 '{id}' 已存在，禁止重复注册"
            )));
        }
        guard.insert(id, handle);
        Ok(())
    }

    /// 取消指定 `request_id` 对应的活动会话（幂等，未找到返回 `false`）
    pub fn cancel(&self, request_id: &str) -> bool {
        self.try_cancel(request_id).is_some()
    }

    /// 尝试原子取消指定 `request_id` 对应的活动会话：
    /// - `None` 表示未在注册表中找到该会话；
    /// - `Some(true)` 表示取消已赢得终态裁决；
    /// - `Some(false)` 表示该会话已被完成/失败终态抢先占有。
    pub fn try_cancel(&self, request_id: &str) -> Option<bool> {
        let handle = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(request_id).cloned()
        };
        handle.map(|cancel_handle| cancel_handle.try_cancel())
    }

    /// 注销并返回指定 `request_id` 的取消句柄
    pub fn remove(&self, request_id: &str) -> Option<AiCancelHandle> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(request_id)
    }

    /// 查询指定 `request_id` 当前是否仍在注册表中
    pub fn contains(&self, request_id: &str) -> bool {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_key(request_id)
    }
}
