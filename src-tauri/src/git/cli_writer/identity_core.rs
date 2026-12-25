//! 身份写入核心模型：帧哈希、目标类型、测试 Hook 与每仓写互斥/纪元管理。

use super::clone_registry::lock_std_mutex;
use crate::ipc::{AppError, RepoIdentityField, RepoIdentityGitConfigKey};
use crate::repo_manager::{derive_repo_id, resolve_canonical_repo_paths, RepoHandle};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::sync::{Arc, OnceLock};

/// 纯 Rust 标准库流式 SHA-256 实现（严格遵循 FIPS 180-4，用于生成确定性 `configVersion` 摘要）
pub(super) struct IdentitySha256 {
    pub(super) state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bits: u64,
}

impl IdentitySha256 {
    const H0: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    pub(super) fn new() -> Self {
        Self {
            state: Self::H0,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    pub(super) fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self
            .total_bits
            .wrapping_add((data.len() as u64).wrapping_shl(3));

        if self.buffer_len > 0 {
            let needed = 64 - self.buffer_len;
            if data.len() < needed {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..64].copy_from_slice(&data[..needed]);
            let block = self.buffer;
            self.compress_block(&block);
            self.buffer_len = 0;
            data = &data[needed..];
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress_block(&block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bits;
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            self.compress_block(&block);
            self.buffer = [0u8; 64];
            self.buffer_len = 0;
        } else {
            self.buffer[self.buffer_len..56].fill(0);
        }

        self.buffer[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buffer;
        self.compress_block(&block);

        let mut digest = [0u8; 32];
        for (idx, word) in self.state.iter().enumerate() {
            digest[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    pub(super) fn finalize_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let digest = self.finalize();
        let mut out = String::with_capacity(64);
        for byte in digest {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    fn compress_block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;

        for (&k_i, &w_i) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

/// 计算任意字节切片的 32 字节 SHA-256 摘要（用于单仓身份配置文件与工作树配置文件内容绑定校验）
pub(super) fn sha256_bytes_32(data: &[u8]) -> [u8; 32] {
    let mut hasher = IdentitySha256::new();
    hasher.update(data);
    hasher.finalize()
}

/// 单仓身份 Git 子进程调用的目标仓库规范路径与隔离环境覆盖上下文
pub(super) struct IdentityGitTarget<'a> {
    pub(super) worktree_root: &'a Path,
    pub(super) git_dir: &'a Path,
    pub(super) common_dir: &'a Path,
    pub(super) extra_envs: &'a [(OsString, OsString)],
}

/// 测试专用单仓身份逐项写入后置钩子类型（允许在写锁内确定性注入外部 `.git/config.lock`、外部改写或链接替换）
pub(super) type IdentityAfterFieldHook = Box<dyn FnMut(RepoIdentityField) + Send + 'static>;

/// 测试专用单仓身份写入细粒度边界钩子集合（零生产路径开销，仅测试注入）
#[derive(Default)]
pub(super) struct IdentityWriteTestHooks {
    pub(super) after_field_hook: Option<IdentityAfterFieldHook>,
    pub(super) before_spawn_hook: Option<Box<dyn FnMut(RepoIdentityGitConfigKey) + Send + 'static>>,
    /// 在 `pre_spawn_check` 完成锚定文件系统核验之后、申请会话启动许可之前触发（专用于 I-R2-P1-02 与真实写入边界回归）
    pub(super) during_pre_spawn_fs_check_hook:
        Option<Box<dyn FnMut(RepoIdentityGitConfigKey) + Send + 'static>>,
    /// 在真实 `git config --local` 子进程已 `spawn` 执行期间、等待退出前触发（真实执行期边界屏障）
    pub(super) during_git_exec_hook:
        Option<Box<dyn FnMut(RepoIdentityGitConfigKey) + Send + 'static>>,
    pub(super) after_exec_before_post_verify_hook:
        Option<Box<dyn FnMut(RepoIdentityGitConfigKey) + Send + 'static>>,
    pub(super) waiting_on_shared_lock_notify: Option<Arc<tokio::sync::Notify>>,
}

/// 测试专用单仓身份读快照钩子类型（允许在读取 `user.name` 后、复核 `version_after` 前注入并发修改）
#[cfg(test)]
pub(super) type IdentityAfterReadNameHook = Box<dyn FnMut(u8) + Send + 'static>;

/// 校验身份读取请求中的 `repo_id` 非空且不含控制字符
pub(super) fn validate_identity_repo_id(repo_id: &str) -> Result<(), AppError> {
    if repo_id.trim().is_empty() {
        return Err(AppError::invalid_input("repoId must not be empty"));
    }
    if repo_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "repoId must not contain control characters",
        ));
    }
    Ok(())
}

/// 复核只读读取前目标仓库句柄在磁盘上的规范身份未发生漂移
pub(super) async fn verify_handle_live_identity_async(handle: &RepoHandle) -> Result<(), AppError> {
    let expected_worktree = handle.worktree_root().to_path_buf();
    let expected_git_dir = handle.git_dir().to_path_buf();
    let expected_common_dir = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let expected_repo_id = handle.repo_id().to_string();
    let (cur_state, cur_index) = handle.current_versions();

    tokio::task::spawn_blocking(move || {
        let actual = resolve_canonical_repo_paths(&expected_worktree).map_err(|err| {
            AppError::stale_state(
                format!(
                    "仓库 '{expected_repo_id}' 在读取身份前发生漂移或不可访问: {}",
                    err.message
                ),
                None,
                Some(cur_state),
                Some(cur_index),
            )
        })?;
        if actual.worktree_root == expected_worktree
            && actual.git_dir == expected_git_dir
            && actual.common_dir == expected_common_dir
            && actual.is_linked_worktree == expected_linked
            && derive_repo_id(&actual.git_dir) == expected_repo_id
        {
            Ok(())
        } else {
            Err(AppError::stale_state(
                format!(
                    "仓库 '{expected_repo_id}' 规范身份已漂移，预期 git_dir='{}'，实际 git_dir='{}'",
                    expected_git_dir.display(),
                    actual.git_dir.display(),
                ),
                None,
                Some(cur_state),
                Some(cur_index),
            ))
        }
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining live repository identity verification: {err}"
        ))
    })?
}

/// 按规范 `common_dir` 维护单仓身份写入单调代次，防止配置写入后全量清除回到原字节时出现 ABA `configVersion` 碰撞
fn shared_identity_write_epochs() -> &'static StdMutex<HashMap<PathBuf, u64>> {
    static EPOCHS: OnceLock<StdMutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    EPOCHS.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// 按规范 `common_dir` 维护共享工作树身份写入异步互斥表，串行化主工作树与所有 linked worktree 的并发身份配置写入
/// （锁序严格遵循 `repo_write_mutex -> common_dir_identity_mutex`，永不反向，彻底消除死锁与互相覆盖）
fn shared_identity_write_mutexes(
) -> &'static StdMutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>> {
    static MUTEXES: OnceLock<StdMutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    MUTEXES.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(super) fn get_shared_identity_write_mutex(common_dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = lock_std_mutex(shared_identity_write_mutexes());
    Arc::clone(
        map.entry(common_dir.to_path_buf())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

pub(super) fn current_identity_write_epoch(common_dir: &Path) -> u64 {
    lock_std_mutex(shared_identity_write_epochs())
        .get(common_dir)
        .copied()
        .unwrap_or(0)
}

pub(super) fn bump_identity_write_epoch(common_dir: &Path) -> u64 {
    let mut map = lock_std_mutex(shared_identity_write_epochs());
    let next = map.get(common_dir).copied().unwrap_or(0).saturating_add(1);
    map.insert(common_dir.to_path_buf(), next);
    next
}
