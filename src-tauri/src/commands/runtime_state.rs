use super::*;

/// 提前取消与已结束请求 ID 有界记忆表容量上限（FIFO 淘汰，严防长时间运行内存泄漏）
pub(crate) const MAX_BOUNDED_CANCEL_RECORD_IDS: usize = 512;

/// 向有界 FIFO 去重集合插入新标识，超出上限时淘汰最旧记录
pub(crate) fn insert_bounded_id(
    order: &mut VecDeque<String>,
    set: &mut HashSet<String>,
    id: String,
) {
    if set.contains(&id) {
        return;
    }
    while order.len() >= MAX_BOUNDED_CANCEL_RECORD_IDS {
        if let Some(oldest) = order.pop_front() {
            set.remove(&oldest);
        } else {
            break;
        }
    }
    set.insert(id.clone());
    order.push_back(id);
}

/// 进程级 AI Commit Message 生成运行时配置（供 `ai_generate_commit_message` 命令读取）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiRuntimeConfig {
    pub client_config: crate::ai::client::AiClientConfig,
    pub char_budget: usize,
    pub include_recent_titles: bool,
    pub recent_title_limit: usize,
}

impl Default for AiRuntimeConfig {
    fn default() -> Self {
        Self {
            client_config: crate::ai::client::AiClientConfig::default(),
            char_budget: crate::ai::context::DEFAULT_AI_CONTEXT_CHAR_BUDGET,
            include_recent_titles: false,
            recent_title_limit: crate::ai::context::DEFAULT_RECENT_TITLE_LIMIT,
        }
    }
}

/// 生产路径固定使用的系统钥匙串账户名（严禁调用方传入自定义账户覆盖）
pub(crate) const FIXED_AI_KEYCHAIN_ACCOUNT: &str = "default";

/// 进程级 AI 运行时配置状态（维护单调确认版本号与当前活跃配置对应版本）
#[derive(Debug, Clone, Default)]
pub(crate) struct AiRuntimeConfigState {
    pub(super) active: Option<AiRuntimeConfig>,
    pub(super) active_config_version: Option<u64>,
    pub(super) confirmed_config_version: u64,
}

/// 前端通过 `action_dispatch("ai.config.sync:<json>", null)` 同步 AI 运行时配置的受控载荷
/// （后端强制固定 `keychain_account = "default"` 与 `allow_insecure_remote_http = false`，忽略任意绕过字段）
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AiConfigSyncPayload {
    pub(super) base_url: String,
    pub(super) model: String,
    #[serde(default)]
    pub(super) system_prompt: Option<String>,
    #[serde(default)]
    pub(super) connect_timeout_ms: Option<u64>,
    #[serde(default)]
    pub(super) idle_timeout_ms: Option<u64>,
    #[serde(default)]
    pub(super) char_budget: Option<usize>,
    #[serde(default)]
    pub(super) include_recent_titles: Option<bool>,
    #[serde(default)]
    pub(super) recent_title_limit: Option<usize>,
}

/// 前端通过 `action_dispatch("ai.secret.set:<json>", null)` 写入系统凭据的受控载荷（不实现 `Debug` 防明文日志泄露）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AiSecretSetPayload {
    pub(super) api_key: String,
    #[serde(default)]
    pub(super) base_url: Option<String>,
}

/// AI 生成取消结果分类（准确区分活跃取消、提前取消登记与已结束幂等）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiCancelStatus {
    /// 命中在途活跃请求并已触发取消令牌与底层连接中止
    CancelledActive,
    /// 请求尚未注册，已原子登记到有界提前取消表，生成启动前将被立即拦截
    RecordedPreCancel,
    /// 请求已到达终态，幂等忽略且不污染提前取消表
    AlreadyFinished,
}

/// 仓库长操作取消结果分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationCancelStatus {
    /// 命中正在执行的真实操作并已触发底层 `CancellationToken`
    CancelledActive,
    /// 操作尚未开始，已原子登记到有界提前取消表
    RecordedPreCancel,
    /// 操作已到达终态，幂等忽略
    AlreadyFinished,
}

pub(crate) struct ActiveAiSession {
    pub(super) repo_id: String,
    pub(super) session_generation: Option<u64>,
    pub(super) window_label: Option<String>,
    pub(super) cancel_handle: crate::ai::client::AiCancelHandle,
    pub(super) context_cancel: crate::env_fix::CancellationToken,
}

/// 进程级 AI 流式生成会话协调器（单把互斥锁原子维护活跃会话、有界提前取消表、有界终态表与仓/会话/窗口归属）
#[derive(Default)]
pub(crate) struct AiSessionCoordinatorState {
    pub(super) active: HashMap<String, ActiveAiSession>,
    pub(super) pre_cancelled_order: VecDeque<String>,
    pub(super) pre_cancelled_set: HashSet<String>,
    pub(super) finished_order: VecDeque<String>,
    pub(super) finished_set: HashSet<String>,
}

pub(crate) struct ActiveOperationEntry {
    pub(super) repo_id: String,
    pub(super) session_generation: Option<u64>,
    pub(super) is_sync: bool,
    pub(super) token: crate::env_fix::CancellationToken,
}

/// 有界提前取消记录键（C-R1-P1-08：绑定 `operation_id`、`repo_id` 与 `session_generation`，防止跨仓/跨会话/跨窗误消费）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PreCancelledOperationKey {
    pub(super) operation_id: String,
    pub(super) repo_id: Option<String>,
    pub(super) session_generation: Option<u64>,
}

/// 有界终态操作记录键（绑定 `operation_id`、`repo_id` 与可选 `session_generation`）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FinishedOperationKey {
    pub(super) operation_id: String,
    pub(super) repo_id: String,
    pub(super) session_generation: Option<u64>,
}

/// 进程级真实写操作取消注册表（绑定 `operation_id -> (repo_id, session_generation, CancellationToken)` 及仓/会话作用域提前取消表）
#[derive(Default)]
pub(crate) struct ActiveOperationRegistryState {
    pub(super) active: HashMap<String, ActiveOperationEntry>,
    pre_cancelled_order: VecDeque<PreCancelledOperationKey>,
    pub(super) pre_cancelled_set: HashSet<PreCancelledOperationKey>,
    finished_order: VecDeque<FinishedOperationKey>,
    finished_set: HashSet<FinishedOperationKey>,
}

impl ActiveOperationRegistryState {
    pub(super) fn insert_pre_cancel(&mut self, key: PreCancelledOperationKey) {
        if self.pre_cancelled_set.contains(&key) {
            return;
        }
        while self.pre_cancelled_order.len() >= MAX_BOUNDED_CANCEL_RECORD_IDS {
            if let Some(oldest) = self.pre_cancelled_order.pop_front() {
                self.pre_cancelled_set.remove(&oldest);
            } else {
                break;
            }
        }
        self.pre_cancelled_set.insert(key.clone());
        self.pre_cancelled_order.push_back(key);
    }

    /// 严格按归属消费提前取消记录：优先 `(op, Some(repo), session_gen)`，其次 `(op, Some(repo), None)`，最后 `(op, None, None)`；
    /// 绝不消费归属其他仓库或其他会话代次的提前取消记录
    pub(super) fn take_matching_pre_cancel(
        &mut self,
        operation_id: &str,
        repo_id: &str,
        session_generation: Option<u64>,
    ) -> bool {
        let mut candidates = Vec::with_capacity(3);
        if session_generation.is_some() {
            candidates.push(PreCancelledOperationKey {
                operation_id: operation_id.to_string(),
                repo_id: Some(repo_id.to_string()),
                session_generation,
            });
        }
        candidates.push(PreCancelledOperationKey {
            operation_id: operation_id.to_string(),
            repo_id: Some(repo_id.to_string()),
            session_generation: None,
        });
        candidates.push(PreCancelledOperationKey {
            operation_id: operation_id.to_string(),
            repo_id: None,
            session_generation: None,
        });
        for candidate in candidates {
            if self.pre_cancelled_set.remove(&candidate) {
                self.pre_cancelled_order.retain(|item| item != &candidate);
                return true;
            }
        }
        false
    }

    /// 清理指定仓库（及可选会话代次）遗留的提前取消记录，避免关仓后滞留
    pub(super) fn remove_pre_cancels_for_repo_session(
        &mut self,
        repo_id: &str,
        session_generation: Option<u64>,
    ) {
        self.pre_cancelled_set.retain(|item| {
            let repo_matches = item.repo_id.as_deref() == Some(repo_id);
            let gen_matches = match session_generation {
                Some(gen_id) => item.session_generation == Some(gen_id),
                None => true,
            };
            !(repo_matches && gen_matches)
        });
        self.pre_cancelled_order
            .retain(|item| self.pre_cancelled_set.contains(item));
    }

    #[cfg(test)]
    pub(crate) fn has_pre_cancel_for_op(&self, operation_id: &str) -> bool {
        self.pre_cancelled_set
            .iter()
            .any(|item| item.operation_id == operation_id)
    }

    pub(super) fn insert_finished(&mut self, key: FinishedOperationKey) {
        if self.finished_set.contains(&key) {
            return;
        }
        while self.finished_order.len() >= MAX_BOUNDED_CANCEL_RECORD_IDS {
            if let Some(oldest) = self.finished_order.pop_front() {
                self.finished_set.remove(&oldest);
            } else {
                break;
            }
        }
        self.finished_set.insert(key.clone());
        self.finished_order.push_back(key);
    }

    pub(super) fn is_finished_for(
        &self,
        operation_id: &str,
        repo_id: Option<&str>,
        session_generation: Option<u64>,
    ) -> bool {
        self.finished_set.iter().any(|rec| {
            rec.operation_id == operation_id
                && repo_id.is_none_or(|r| rec.repo_id == r)
                && session_generation.is_none_or(|g| {
                    rec.session_generation.is_none() || rec.session_generation == Some(g)
                })
        })
    }

    pub(super) fn remove_finished_for(
        &mut self,
        operation_id: &str,
        repo_id: &str,
        session_generation: Option<u64>,
    ) {
        self.finished_set.retain(|rec| {
            !(rec.operation_id == operation_id
                && rec.repo_id == repo_id
                && rec.session_generation == session_generation)
        });
        self.finished_order
            .retain(|rec| self.finished_set.contains(rec));
    }
}
