//! 文件系统身份、目录钉住句柄与 OS 适配包装/凭据边界

use super::*;

/// 跨平台底层文件系统节点身份标识（POSIX 使用 `(dev, ino)`，Windows 使用卷序列号与 64 位文件索引）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume_id: u64,
    pub file_id_high: u64,
    pub file_id_low: u64,
}

/// 经非跟随校验读取到的常规文件底层身份、硬链接数与只读属性
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegularFileNoFollowInfo {
    pub identity: FileIdentity,
    pub nlink: u64,
    pub readonly: bool,
}

/// 基于已钉住目录句柄执行非跟随校验观察到的目录子项状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedChildEntryInfo {
    /// 子项自身为符号链接或 Windows 重解析点（含悬空链接）
    SymlinkOrReparse,
    /// 子项为常规非链接文件及其节点身份、硬链接数与只读属性
    RegularFile(RegularFileNoFollowInfo),
    /// 子项为目录、FIFO、设备或其他非常规文件类型
    OtherFileType,
}

/// 跨写入期存活的底层内核目录钉住句柄：
/// - POSIX 持有已核验目录的文件描述符，支持锚定目录 fd 非跟随打开/校验/受约束删除直接子项，以及通过 `pre_exec` 绑定子进程工作目录；
/// - Windows 以不含 `FILE_SHARE_DELETE` 的共享模式持有目标目录及其整条祖先目录链句柄，并经 `GetFinalPathNameByHandleW` 校验内核路径未漂移。
pub struct PinnedDirectoryHandle {
    inner: os_adapter::OsPinnedDirectory,
}

impl PinnedDirectoryHandle {
    /// 返回被钉住目录的底层文件系统节点身份
    pub fn identity(&self) -> FileIdentity {
        self.inner.identity()
    }

    /// 返回打开时校验通过的目录路径
    pub fn path(&self) -> &std::path::Path {
        self.inner.path()
    }

    /// 通过已钉住目录句柄安全设置目录权限并读回核验，彻底杜绝经已替换符号链接修改仓库外目录权限（R2-07）
    pub fn set_permissions_verified(
        &self,
        perms: &std::fs::Permissions,
        expected_mode: u32,
    ) -> std::io::Result<()> {
        self.inner.set_permissions_verified(perms, expected_mode)
    }

    fn validate_child_name_for_target(name: &str, target: PlatformTarget) -> std::io::Result<()> {
        let forbids_backslash = target == PlatformTarget::Windows;
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || (forbids_backslash && name.contains('\\'))
            || name.contains('\0')
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must be a single safe filename",
            ));
        }
        Ok(())
    }

    fn validate_child_name(name: &str) -> std::io::Result<()> {
        Self::validate_child_name_for_target(name, current_platform())
    }

    fn validate_child_name_os(name: &std::ffi::OsStr) -> std::io::Result<()> {
        if name.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must not be empty",
            ));
        }
        let mut comps = std::path::Path::new(name).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(single)), None) if single == name => {}
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned directory child entry name must be a single safe filename",
                ));
            }
        }
        // P1-R4-06：按当前平台区分真实路径分隔符与普通文件名字符（POSIX 允许 `\` 作为字面文件名字符，Windows 拒绝 `\`）
        let forbids_backslash = current_platform() == PlatformTarget::Windows;
        let lossy = name.to_string_lossy();
        if lossy.contains('/') || (forbids_backslash && lossy.contains('\\')) || lossy.contains('\0')
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must not contain path separators or NUL",
            ));
        }
        Ok(())
    }

    /// 锚定在当前已钉住目录上非跟随核验直接子项（拒绝路径分隔符、NUL 与 `.`/`..`；永不阻塞于 FIFO）
    pub fn inspect_child_entry_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<Option<PinnedChildEntryInfo>> {
        Self::validate_child_name(name)?;
        self.inner.inspect_child_entry_nofollow(name)
    }

    /// 锚定在当前已钉住目录上以非跟随、非阻塞方式打开直接常规子文件句柄，返回同一句柄的元数据与只读 `File`：
    /// - 不存在时返回 `Ok(None)`；符号链接、重解析点或非常规文件（含 FIFO/设备/目录）立即返回 `InvalidInput` 错误；
    /// - Windows 上 `allow_delete_share=false` 时不授予 `FILE_SHARE_WRITE | FILE_SHARE_DELETE`；
    ///   `allow_delete_share=true` 时仅授予 `FILE_SHARE_READ | FILE_SHARE_DELETE`。
    pub fn open_child_regular_file_nofollow(
        &self,
        name: &str,
        allow_delete_share: bool,
    ) -> std::io::Result<Option<(RegularFileNoFollowInfo, std::fs::File)>> {
        Self::validate_child_name(name)?;
        self.inner
            .open_child_regular_file_nofollow(name, allow_delete_share)
    }

    /// 锚定在当前已钉住目录上按原始 `OsStr` 文件名非跟随、非阻塞打开直接常规子文件（支持含换行等任意合法字节文件名）
    pub fn open_child_regular_file_nofollow_os(
        &self,
        name: &std::ffi::OsStr,
        allow_delete_share: bool,
    ) -> std::io::Result<Option<(RegularFileNoFollowInfo, std::fs::File)>> {
        Self::validate_child_name_os(name)?;
        self.inner
            .open_child_regular_file_nofollow_os(name, allow_delete_share)
    }

    /// 锚定在当前已钉住目录上独占新建常规子文件（`O_CREAT|O_EXCL|O_NOFOLLOW` / `CREATE_NEW`，不经绝对路径解析，P1-07）
    pub fn create_child_file_exclusive_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<(RegularFileNoFollowInfo, std::fs::File)> {
        Self::validate_child_name(name)?;
        self.inner.create_child_file_exclusive_nofollow(name)
    }

    /// 仅测试用：注入创建后首次元数据查询失败以覆盖空临时文件自动清理与残留诊断（P2-R7-03）
    #[cfg(test)]
    pub(crate) fn create_child_file_exclusive_nofollow_with_probe_for_test<FMeta>(
        &self,
        name: &str,
        probe_metadata: FMeta,
    ) -> std::io::Result<(RegularFileNoFollowInfo, std::fs::File)>
    where
        FMeta: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
    {
        Self::validate_child_name(name)?;
        self.inner
            .create_child_file_exclusive_nofollow_with_probe(name, probe_metadata)
    }

    /// 锚定在当前已钉住目录上接管已打开的临时文件句柄并安全清理（POSIX swap-guard，Windows 句柄直删，P1-07 / P2-N02）
    pub fn dispose_open_child_file_handle(
        &self,
        name: &str,
        expected_identity: FileIdentity,
        file: std::fs::File,
    ) -> std::io::Result<bool> {
        Self::validate_child_name(name)?;
        self.inner
            .dispose_open_child_file_handle(name, expected_identity, file)
    }

    /// 锚定在当前已钉住目录上，将已完成落盘与附属属性复制校验的独占临时文件原子替换已有常规目标文件（不将整文件载入内存，支持大文件，P0-R5-02）
    pub fn replace_existing_child_with_verified_temp_nofollow(
        &self,
        tmp_name: &str,
        tmp_identity: FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
        expected_target_identity: FileIdentity,
    ) -> std::io::Result<()> {
        Self::validate_child_name(tmp_name)?;
        Self::validate_child_name_os(target_name)?;
        self.inner.replace_existing_child_with_verified_temp_nofollow(
            tmp_name,
            tmp_identity,
            tmp_file,
            target_name,
            expected_target_identity,
        )
    }

    /// 仅测试用：分别注入 `tmp_file.metadata()` 与 `target_file.metadata()` 的普通读取错误，验证清理守卫与诊断（P2-R6-03 / P2-R7-01）
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replace_existing_child_with_verified_temp_nofollow_with_probes_for_test<
        FTmp,
        FTarget,
    >(
        &self,
        tmp_name: &str,
        tmp_identity: FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
        expected_target_identity: FileIdentity,
        probe_tmp_meta: FTmp,
        probe_target_meta: FTarget,
    ) -> std::io::Result<()>
    where
        FTmp: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
        FTarget: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
    {
        Self::validate_child_name(tmp_name)?;
        Self::validate_child_name_os(target_name)?;
        self.inner
            .replace_existing_child_with_verified_temp_nofollow_with_probes(
                tmp_name,
                tmp_identity,
                tmp_file,
                target_name,
                expected_target_identity,
                probe_tmp_meta,
                probe_target_meta,
            )
    }

    /// 锚定在当前已钉住目录上，将已完成落盘的独占临时文件以禁止覆盖模式原子发布为新目标文件（用于已删除文本文件反向创建，P1-R6-03）
    pub fn publish_new_child_from_verified_temp_no_replace_nofollow(
        &self,
        tmp_name: &str,
        tmp_identity: FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
    ) -> std::io::Result<()> {
        Self::validate_child_name(tmp_name)?;
        Self::validate_child_name_os(target_name)?;
        self.inner
            .publish_new_child_from_verified_temp_no_replace_nofollow(
                tmp_name,
                tmp_identity,
                tmp_file,
                target_name,
            )
    }

    /// 锚定在当前已钉住目录上执行 Compare-And-Swap 原子临时文件发布（全程持有并重验临时文件字节与身份、保护并发新建与并发修改，P0-06 / P0-N03 / P1-07）
    #[allow(clippy::too_many_arguments)]
    pub fn commit_verified_temp_child_cas_with_barrier<FBeforeCommit>(
        &self,
        tmp_name: &str,
        tmp_identity: FileIdentity,
        tmp_file: std::fs::File,
        expected_new_bytes: &[u8],
        target_name: &str,
        expected_old_target: Option<(FileIdentity, &[u8])>,
        before_atomic_commit: FBeforeCommit,
    ) -> std::io::Result<()>
    where
        FBeforeCommit: FnOnce() -> std::io::Result<()>,
    {
        Self::validate_child_name(tmp_name)?;
        Self::validate_child_name(target_name)?;
        self.inner.commit_verified_temp_child_cas_with_barrier(
            tmp_name,
            tmp_identity,
            tmp_file,
            expected_new_bytes,
            target_name,
            expected_old_target,
            before_atomic_commit,
        )
    }

    /// 锚定在当前已钉住目录句柄上核验父目录身份与直接子项类型和节点身份（绝不跟随符号链接，P0-05 / P0-R3-01）
    pub fn verify_pinned_child_identity_nofollow(
        &self,
        child_name: &std::ffi::OsStr,
        expected_child_identity: FileIdentity,
        expect_dir: bool,
        expect_symlink: bool,
    ) -> std::io::Result<()> {
        Self::validate_child_name_os(child_name)?;
        self.inner.verify_pinned_child_identity_nofollow(
            child_name,
            expected_child_identity,
            expect_dir,
            expect_symlink,
        )
    }

    /// 锚定在当前已钉住目录上核验子项身份后，经目录句柄相对原子无覆盖移动至目标已钉住目录（绝不按绝对路径重新解析父目录，P0-05）
    #[allow(clippy::too_many_arguments)]
    pub fn rename_verified_child_to_pinned_dir_no_replace_with_barrier<FBeforeMove>(
        &self,
        child_name: &std::ffi::OsStr,
        expected_child_identity: FileIdentity,
        expect_dir: bool,
        expect_symlink: bool,
        dst_dir: &PinnedDirectoryHandle,
        dst_name: &std::ffi::OsStr,
        before_move_commit: FBeforeMove,
    ) -> std::io::Result<()>
    where
        FBeforeMove: FnOnce() -> std::io::Result<()>,
    {
        Self::validate_child_name_os(child_name)?;
        Self::validate_child_name_os(dst_name)?;
        self.inner
            .rename_verified_child_to_pinned_dir_no_replace_with_barrier(
                child_name,
                expected_child_identity,
                expect_dir,
                expect_symlink,
                &dst_dir.inner,
                dst_name,
                before_move_commit,
            )
    }

    /// 锚定在当前已钉住目录上仅当子文件底层节点身份匹配时执行相对安全删除（POSIX 走 swap-guard，Windows 走句柄直删，P1-07）
    pub fn unlink_child_if_identity_matches(
        &self,
        name: &str,
        expected_identity: FileIdentity,
    ) -> std::io::Result<bool> {
        Self::validate_child_name(name)?;
        self.inner
            .unlink_child_if_identity_matches(name, expected_identity)
    }

    /// 锚定在当前已钉住目录上核对对象节点身份、类型、硬链接上限、长度与内容摘要后执行受约束删除（强制提供 `expected_identity`，绝不允许传 `None`）：
    /// - POSIX：通过内核非跟随原子双向交换（macOS `renameatx_np(RENAME_SWAP)`、Linux `renameat2(RENAME_EXCHANGE)`）将待删目录项换入独占哨兵槽位，
    ///   核验槽位对象身份匹配后再删除，若在最后空窗被替换则原子无损换回原路径并返回 `InvalidInput`；不支持原子交换的文件系统同样返回 `InvalidInput`；
    /// - Windows：单次打开不跟随句柄核验节点身份、类型与内容流，仅在单硬链接时清除只读属性并经 `FileDispositionInfo` 原子删除。
    #[allow(clippy::too_many_arguments)]
    pub fn unlink_verified_child_entry_nofollow<FFile, FLink>(
        &self,
        name: &std::ffi::OsStr,
        expected_identity: FileIdentity,
        expect_symlink: bool,
        expected_max_nlink: u64,
        expected_len: u64,
        verify_file_stream: FFile,
        verify_symlink_target: FLink,
    ) -> std::io::Result<()>
    where
        FFile: FnOnce(&mut std::fs::File) -> std::io::Result<bool>,
        FLink: FnOnce(&[u8]) -> bool,
    {
        self.unlink_verified_child_entry_nofollow_with_barrier(
            name,
            expected_identity,
            expect_symlink,
            expected_max_nlink,
            expected_len,
            verify_file_stream,
            verify_symlink_target,
            || {},
        )
    }

    /// 带平台层“最终复核完成后、实际原子删除提交紧邻前”同步屏障回调的受约束删除入口（生产路径传空闭包 `|| {}` 零开销）
    #[allow(clippy::too_many_arguments)]
    pub fn unlink_verified_child_entry_nofollow_with_barrier<FFile, FLink, FCommit>(
        &self,
        name: &std::ffi::OsStr,
        expected_identity: FileIdentity,
        expect_symlink: bool,
        expected_max_nlink: u64,
        expected_len: u64,
        verify_file_stream: FFile,
        verify_symlink_target: FLink,
        before_atomic_commit: FCommit,
    ) -> std::io::Result<()>
    where
        FFile: FnOnce(&mut std::fs::File) -> std::io::Result<bool>,
        FLink: FnOnce(&[u8]) -> bool,
        FCommit: FnOnce(),
    {
        Self::validate_child_name_os(name)?;
        self.inner
            .unlink_verified_child_entry_nofollow_with_barrier(
                name,
                expected_identity,
                expect_symlink,
                expected_max_nlink,
                expected_len,
                verify_file_stream,
                verify_symlink_target,
                before_atomic_commit,
            )
    }

    /// 锚定在当前已钉住目录上核对目录节点身份后删除空直接子目录（POSIX `unlinkat(AT_REMOVEDIR)`，Windows 句柄 `FileDispositionInfo`）
    pub fn rmdir_child_dir_nofollow(
        &self,
        name: &std::ffi::OsStr,
        expected_identity: FileIdentity,
    ) -> std::io::Result<()> {
        Self::validate_child_name_os(name)?;
        self.inner.rmdir_child_dir_nofollow(name, expected_identity)
    }

    /// 将待启动子进程的工作目录绑定到当前被钉住目录（POSIX 通过 `pre_exec` 执行 async-signal-safe `fchdir(2)`；Windows 校验内核句柄路径后绑定目录）
    pub fn bind_command_cwd(&self, cmd: &mut std::process::Command) -> std::io::Result<()> {
        self.inner.bind_command_cwd(cmd)
    }

    /// 将身份配置写入子进程严格绑定到当前钉住目录，并在紧邻进程启动/执行前复核祖先目录链、目标目录身份、`config.lock` 缺失、`config` 节点身份与完整原始字节
    pub fn bind_strict_identity_command_cwd(
        &self,
        cmd: &mut std::process::Command,
        expected_ancestors_and_dir: &[(std::path::PathBuf, FileIdentity)],
        expected_config_identity: Option<FileIdentity>,
        expected_config_bytes: Option<std::sync::Arc<[u8]>>,
    ) -> std::io::Result<()> {
        self.inner.bind_strict_identity_command_cwd(
            cmd,
            expected_ancestors_and_dir,
            expected_config_identity,
            expected_config_bytes,
        )
    }

    /// 仅锚定在已持有的内核目录句柄上绑定身份回滚子进程（用于原目录路径已漂移/被移走时，严禁经由外部新路径访问诱饵，并在执行前核验该句柄内 `config.lock` 缺失与 `config` 身份和字节）
    pub fn bind_pinned_fd_identity_command_cwd(
        &self,
        cmd: &mut std::process::Command,
        expected_config_identity: Option<FileIdentity>,
        expected_config_bytes: Option<std::sync::Arc<[u8]>>,
    ) -> std::io::Result<()> {
        self.inner.bind_pinned_fd_identity_command_cwd(
            cmd,
            expected_config_identity,
            expected_config_bytes,
        )
    }
}
/// 将原始字节路径无损转换为平台 `PathBuf`（POSIX 保留原始字节，Windows 按 UTF-8 校验）
pub fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    os_adapter::path_buf_from_raw_bytes(bytes)
}

/// 为子进程配置独立进程组（POSIX 设置 `process_group(0)`，Windows 保持空操作避免覆盖 `CREATE_NO_WINDOW`）
pub fn prepare_process_group(cmd: &mut std::process::Command) {
    os_adapter::prepare_process_group(cmd);
}

/// 按进程树终止指定 PID（POSIX 向 `-pid` 发送 SIGTERM/SIGKILL，Windows 调用 `taskkill /F /T`）
pub fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to terminate process ID 0",
        ));
    }
    os_adapter::terminate_process_tree_step(pid, force_kill)
}

/// 异步按进程树终止指定 PID，区分已发送信号与进程组已退出（真实失败返回 Err）
#[cfg(not(platform_branch_harness))]
pub async fn terminate_process_tree_step_async(
    pid: u32,
    force_kill: bool,
) -> std::io::Result<ProcessSignalOutcome> {
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to terminate process ID 0",
        ));
    }
    os_adapter::terminate_process_tree_step_async(pid, force_kill).await
}

/// 检查指定 PID 进程是否仍存活
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    os_adapter::is_process_alive(pid)
}

/// 异步检测指定进程组（`-pid`）是否仍有成员存活
#[cfg(not(platform_branch_harness))]
pub async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
    if pid == 0 {
        return Ok(false);
    }
    os_adapter::is_process_group_alive_async(pid).await
}

/// 设置文件八进制权限位（POSIX 调用 `set_permissions(mode)`，Windows 为空操作；供跨平台权限回归测试使用）
#[cfg(test)]
pub fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    os_adapter::set_file_mode(path, mode)
}

/// 为脚本或可执行文件设置可执行权限（POSIX 设为 `0o755`，Windows 为空操作）
pub fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::set_executable_permissions(path)
}

/// 强制设置隔离敏感目录为仅当前用户可访问的私有权限（POSIX 设为 `0o700`，Windows 核验非重解析点目录）
pub fn set_private_dir_permissions(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::set_private_dir_permissions(path)
}

/// 强制设置隔离敏感文件为仅当前用户可读写权限（POSIX 设为 `0o600`，Windows 核验非重解析点常规文件）
pub fn set_private_file_permissions(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::set_private_file_permissions(path)
}

/// 以私有权限（POSIX `0o600`）与非跟随语义独占创建常规新文件（绝不覆盖已有文件或跟随符号链接）
pub fn create_private_file_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    os_adapter::create_private_file_new(path)
}

/// 跨平台测试辅助：校验隔离凭据目录与文件权限符合当前平台私有约束（POSIX 严格断言 `0o700`/`0o600`）
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn verify_private_permissions_for_test(
    dir: &std::path::Path,
    file: &std::path::Path,
) -> Result<(), String> {
    os_adapter::verify_private_permissions_for_test(dir, file)
}

/// D0 隔离模式专用：通过固定目录句柄与非跟随常规文件句柄安全读取隔离应用数据文件（P0-01 防逃逸，P2-01 严禁非隔离生产路径误用）：
/// - 必须提供启动期钉住的预期目录身份 `expected_dir_identity`，父目录缺失或身份漂移立即返回错误；
/// - 目标子文件不存在返回 `Ok(None)`；符号链接、重解析点、目录、FIFO/设备或多硬链接文件（`nlink != 1`）一律返回 `InvalidInput` 拒绝读取。
pub fn read_pinned_regular_file_nofollow(
    path: &std::path::Path,
    expected_dir_identity: FileIdentity,
) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Target file path is missing parent directory",
        )
    })?;
    let file_name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Target file path is missing file name",
        )
    })?;

    let pinned_dir = open_pinned_directory_nofollow(parent)?;
    if pinned_dir.identity() != expected_dir_identity {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Pinned application data directory identity drifted before read",
        ));
    }

    let opened = pinned_dir.open_child_regular_file_nofollow_os(file_name, false)?;
    let Some((info, mut file)) = opened else {
        let live_id = symlink_file_identity(parent)?;
        if live_id != pinned_dir.identity() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned application data directory identity drifted while checking missing file",
            ));
        }
        return Ok(None);
    };

    if info.nlink != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Refusing to read multi-hardlinked application data file '{}' (nlink={})",
                path.display(),
                info.nlink
            ),
        ));
    }

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;

    let live_id = symlink_file_identity(parent)?;
    if live_id != pinned_dir.identity() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Pinned application data directory identity drifted during read",
        ));
    }

    Ok(Some(bytes))
}

/// D0 隔离模式专用：写入隔离应用数据文件前固定父目录句柄并核验目标条目归属（P0-01 防逃逸，P2-01 严禁非隔离生产路径误用）：
/// - 拒绝重建缺失的隔离目录，并严格核验父目录身份等于 `expected_dir_identity`；
/// - 若目标已存在，拒绝符号链接、重解析点、非常规文件以及多硬链接文件（`nlink != 1`）。
pub fn verify_pinned_regular_file_target_for_write(
    target_path: &std::path::Path,
    expected_dir_identity: FileIdentity,
) -> std::io::Result<PinnedDirectoryHandle> {
    let parent = target_path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Target file path is missing parent directory",
        )
    })?;
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Target file path must have a valid UTF-8 file name",
            )
        })?;

    let pinned_dir = open_pinned_directory_nofollow(parent)?;
    if pinned_dir.identity() != expected_dir_identity {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Pinned application data directory identity drifted before write",
        ));
    }

    match pinned_dir.inspect_child_entry_nofollow(file_name)? {
        None => {}
        Some(PinnedChildEntryInfo::RegularFile(info)) if info.nlink == 1 => {}
        Some(PinnedChildEntryInfo::RegularFile(info)) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Refusing to replace multi-hardlinked file '{}' (nlink={})",
                    target_path.display(),
                    info.nlink
                ),
            ));
        }
        Some(PinnedChildEntryInfo::SymlinkOrReparse) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Refusing to replace symlink or reparse point '{}'",
                    target_path.display()
                ),
            ));
        }
        Some(PinnedChildEntryInfo::OtherFileType) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Refusing to replace non-regular file '{}'",
                    target_path.display()
                ),
            ));
        }
    }

    Ok(pinned_dir)
}

/// 在已钉住父目录句柄上二次核验目录身份与目标文件归属后执行平台原生原子替换
pub fn atomic_replace_pinned_regular_file(
    pinned_dir: &PinnedDirectoryHandle,
    tmp_path: &std::path::Path,
    target_path: &std::path::Path,
) -> std::io::Result<()> {
    let parent = target_path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Target file path is missing parent directory",
        )
    })?;
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Target file path must have a valid UTF-8 file name",
            )
        })?;

    if is_symlink_or_reparse_point(parent)?
        || symlink_file_identity(parent)? != pinned_dir.identity()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Pinned directory identity drifted right before atomic replace",
        ));
    }

    match pinned_dir.inspect_child_entry_nofollow(file_name)? {
        None => {}
        Some(PinnedChildEntryInfo::RegularFile(info)) if info.nlink == 1 => {}
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Target entry '{}' became symlink, non-regular, or multi-hardlinked before atomic replace",
                    target_path.display()
                ),
            ));
        }
    }

    atomic_replace_file(tmp_path, target_path)?;

    if is_symlink_or_reparse_point(parent)?
        || symlink_file_identity(parent)? != pinned_dir.identity()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Pinned directory identity drifted after atomic replace",
        ));
    }
    Ok(())
}

/// 检查路径是否为真实可执行普通文件（POSIX 校验 `is_file() && access(X_OK) == 0`，Windows 校验 `is_file()`）
pub fn is_executable_file(path: &std::path::Path) -> bool {
    os_adapter::is_executable_file(path)
}

/// 按 Git 规范依据已打开常规文件的元数据判定是否应写入 `100755` 可执行模式（POSIX 检查所有者执行位 `0o100`，Windows 恒为 `false`，P1-R3-07）
pub fn is_git_executable_mode(meta: &std::fs::Metadata) -> bool {
    os_adapter::is_git_executable_mode(meta)
}

/// 返回标准 `Permissions` 的跨平台确定性权限指纹（POSIX 返回 `mode & 0o7777`，Windows 返回只读位标记）
pub fn permissions_mode_fingerprint(perms: &std::fs::Permissions) -> u32 {
    os_adapter::permissions_mode_fingerprint(perms)
}

/// 跨平台创建符号链接（POSIX 调用 `symlink`，Windows 按目标类型调用 `symlink_dir` / `symlink_file`）
pub fn create_symlink_entry(
    target: &std::path::Path,
    link: &std::path::Path,
    target_is_dir: bool,
) -> std::io::Result<()> {
    os_adapter::create_symlink_entry(target, link, target_is_dir)
}

/// 基于已打开常规文件句柄读取需要跨替换保留的扩展属性与资源分支（macOS 含 `com.apple.ResourceFork`，Linux 含 `user.*`，Windows 含 NTFS 命名数据流 ADS，P0-R4-02 / P0-R7-02）
pub fn read_file_xattrs(file: &std::fs::File) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    os_adapter::read_file_xattrs(file)
}

/// 非跟随读取符号链接自身的扩展属性与资源分支（绝不跟随链接目标，查询失败 fail-closed，P0-R7-02）
pub fn read_symlink_xattrs_nofollow(
    path: &std::path::Path,
) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    os_adapter::read_symlink_xattrs_nofollow(path)
}

/// 将扩展属性、资源分支或 Windows NTFS 命名数据流逐项写入新常规文件句柄并读回逐字节核验一致（P0-R4-02 / P0-R7-02）
pub fn apply_and_verify_file_xattrs(
    file: &std::fs::File,
    expected_xattrs: &[(Vec<u8>, Vec<u8>)],
) -> std::io::Result<()> {
    os_adapter::apply_and_verify_file_xattrs(file, expected_xattrs)
}

/// 基于已打开常规文件句柄读取需要跨替换保留的文件级扩展 ACL（macOS 经 `acl_get_fd_np(ACL_TYPE_EXTENDED)` fail-closed 读取，P1-R6-06 / P1-R7-04）
pub fn read_file_acl(file: &std::fs::File) -> std::io::Result<Option<Vec<u8>>> {
    os_adapter::read_file_acl(file)
}

/// 将文件级扩展 ACL 精确同步到新常规文件句柄并读回核验一致：
/// - `Some(expected)`：写入并读回确认与原 ACL 逐字节一致；
/// - `None`：在 macOS 显式清除可能从父目录继承的额外 ACL 并读回确认无扩展 ACL（绝不扩大读取权限，P1-R6-06 / P1-R7-04）。
pub fn apply_and_verify_file_acl(
    file: &std::fs::File,
    expected_acl: Option<&[u8]>,
) -> std::io::Result<()> {
    os_adapter::apply_and_verify_file_acl(file, expected_acl)
}

/// 计算整文件恢复后应保留的目标权限：保留原文件的非 Git 权限位（如 `0600` / `0640`），仅按 Index 模式与 `core.filemode` 处理执行位（P1-R7-05）
pub fn resolve_restored_file_permissions(
    orig_perms: &std::fs::Permissions,
    index_is_executable: bool,
    core_filemode: bool,
) -> std::fs::Permissions {
    os_adapter::resolve_restored_file_permissions(orig_perms, index_is_executable, core_filemode)
}

/// 跨平台纯函数：按 Git 语义计算 POSIX 文件恢复后的目标八进制权限位（P1-R7-05 / P1-R8-05）：
/// - `core.filemode=false` 时原样保留 `orig_mode`；
/// - 所有者执行位（`0o100`）已与 Index 目标模式一致时，完整保留 `orig_mode`（不改动组及其他用户的既有执行位，如 `0740` 保持 `0740`、`0711` 保持 `0711`）；
/// - Index 为 `100755` 且所有者无执行位时，仅补齐所有者执行位（如 `0640 -> 0740`、`0600 -> 0700`），绝不依据读权限隐式扩展组/其他用户执行位；
/// - Index 为 `100644` 且所有者有执行位时，清除执行位（如 `0755 -> 0644`），保留全部读写位与特殊位（setuid/setgid/sticky）。
pub(crate) fn compute_restored_posix_mode(
    orig_mode: u32,
    index_is_executable: bool,
    core_filemode: bool,
) -> u32 {
    if !core_filemode {
        return orig_mode;
    }
    let owner_exec = (orig_mode & 0o100) != 0;
    if owner_exec == index_is_executable {
        return orig_mode;
    }
    let special_bits = orig_mode & !0o777;
    let rwx_bits = orig_mode & 0o777;
    let next_rwx = if index_is_executable {
        // Index 为 `100755` 且所有者原本无执行位：仅补所有者执行位，不隐式放宽组/其他用户权限
        rwx_bits | 0o100
    } else {
        // Index 为 `100644` 且所有者原本有执行位：清除执行位，保留全部读写位（如 `0755 -> 0644`、`0600` 保持 `0600`）
        rwx_bits & 0o666
    };
    special_bits | next_rwx
}

/// 跨平台纯函数：判定 Windows `FindFirstStreamW` 失败错误码结合卷 `FILE_NAMED_STREAMS` 能力后，
/// 是否可安全归类为“无命名数据流”（返回 `true` 视为空集合，`false` 必须按真实查询错误 fail-closed 返回，P1-R8-08）：
/// - `ERROR_INVALID_FUNCTION (1)`、`ERROR_HANDLE_EOF (38)`、`ERROR_NOT_SUPPORTED (50)`：沿用既有语义，视为空集合；
/// - `ERROR_INVALID_PARAMETER (87)`：仅在明确查得目标卷不支持命名流（`Some(false)`，如 FAT32/exFAT）时视为空集合；
///   若卷支持命名流（`Some(true)`）或卷能力无法确认（`None`），仍按查询错误 fail-closed 拒绝；
/// - 其他错误码或缺失错误码：一律 fail-closed 拒绝。
#[allow(dead_code)]
pub(crate) fn is_windows_find_stream_empty_or_unsupported(
    raw_os_error: Option<i32>,
    volume_supports_named_streams: Option<bool>,
) -> bool {
    const WIN_ERROR_INVALID_FUNCTION: i32 = 1;
    const WIN_ERROR_HANDLE_EOF: i32 = 38;
    const WIN_ERROR_NOT_SUPPORTED: i32 = 50;
    const WIN_ERROR_INVALID_PARAMETER: i32 = 87;

    match raw_os_error {
        Some(WIN_ERROR_INVALID_FUNCTION | WIN_ERROR_HANDLE_EOF | WIN_ERROR_NOT_SUPPORTED) => true,
        Some(WIN_ERROR_INVALID_PARAMETER) => volume_supports_named_streams == Some(false),
        _ => false,
    }
}

/// 跨平台纯函数：校验 macOS `acl_get_entry` 非零返回后经 `acl_to_text` 得到的文本是否确认为合法的空 ACL（P1-R7-04，fail-closed）
pub(crate) fn classify_darwin_acl_entry_probe(
    get_entry_rc: i32,
    acl_text: Option<&str>,
) -> std::io::Result<bool> {
    if get_entry_rc == 0 {
        return Ok(true);
    }
    let Some(text) = acl_text else {
        return Err(std::io::Error::other(
            "查询 macOS 文件级 ACL 条目返回错误且无法序列化 ACL 文本，已按 fail-closed 拒绝视为空 ACL",
        ));
    };
    let mut non_empty_lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = non_empty_lines.next();
    let second = non_empty_lines.next();
    if first.is_some_and(|hdr| hdr.starts_with("!#acl")) && second.is_none() {
        Ok(false)
    } else {
        Err(std::io::Error::other(
            "macOS acl_get_entry 返回非零但 ACL 文本包含非空条目或格式异常，已按 fail-closed 拒绝视为空 ACL",
        ))
    }
}

/// 跨平台纯函数：构造仅允许当前 Windows 用户 SID 访问且阻断父目录继承的 Protected DACL SDDL 字符串（P1-R7-06）
#[allow(dead_code)]
pub(crate) fn build_windows_private_dacl_sddl(user_sid: &str, is_dir: bool) -> Result<String, String> {
    let trimmed = user_sid.trim();
    if !trimmed.starts_with("S-1-")
        || trimmed.len() < 7
        || !trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b'S')
    {
        return Err(format!("无效的 Windows 用户 SID 格式: '{trimmed}'"));
    }
    if is_dir {
        Ok(format!("D:P(A;OICI;FA;;;{trimmed})"))
    } else {
        Ok(format!("D:P(A;;FA;;;{trimmed})"))
    }
}

/// 跨平台纯函数：严格核验 Windows 句柄查询回来的 SDDL DACL 字符串确实开启了 `P`（`SE_DACL_PROTECTED` 禁止继承）
/// 且仅授予预期当前用户 SID 访问权限，绝不含 `WD`/`AU`/`BU` 等共享主体或空 DACL（P1-R7-06）
#[allow(dead_code)]
pub(crate) fn verify_windows_private_dacl_sddl(
    actual_sddl: &str,
    expected_user_sid: &str,
) -> Result<(), String> {
    let trimmed = actual_sddl.trim();
    let Some(rest) = trimmed.strip_prefix("D:") else {
        return Err(format!("Windows 安全描述符缺少 DACL 段落: '{trimmed}'"));
    };
    let Some(first_ace_idx) = rest.find('(') else {
        return Err(format!(
            "Windows 安全描述符 DACL 缺少显式当前用户 ACE（可能为空 DACL 或无效）: '{trimmed}'"
        ));
    };
    let flags = &rest[..first_ace_idx];
    if !flags.contains('P') {
        return Err(format!(
            "Windows 临时对象 DACL 未开启 SE_DACL_PROTECTED（P），仍可能继承共享目录访问权限: '{trimmed}'"
        ));
    }
    let aces_part = &rest[first_ace_idx..];
    let mut cursor = aces_part;
    let mut found_user_allow = false;
    while !cursor.is_empty() {
        let Some(after_open) = cursor.strip_prefix('(') else {
            return Err(format!("Windows DACL SDDL 格式异常: '{trimmed}'"));
        };
        let Some(close_idx) = after_open.find(')') else {
            return Err(format!("Windows DACL SDDL 括号不闭合: '{trimmed}'"));
        };
        let ace_body = &after_open[..close_idx];
        cursor = &after_open[close_idx + 1..];

        let fields: Vec<&str> = ace_body.split(';').collect();
        if fields.len() != 6 {
            return Err(format!("Windows ACE 段字段数异常: '({ace_body})'"));
        }
        let ace_type = fields[0];
        let ace_flags = fields[1];
        let trustee = fields[5];
        if ace_flags.contains("ID") {
            return Err(format!(
                "Windows 临时对象仍携带继承自父目录的 ACE（ID）: '({ace_body})'"
            ));
        }
        if ace_type != "A" {
            return Err(format!(
                "Windows 临时对象存在非预期类型的 ACE: '({ace_body})'"
            ));
        }
        if trustee != expected_user_sid && trustee != "OW" {
            return Err(format!(
                "Windows 临时对象授予了当前用户之外主体（'{trustee}'）的访问权限: '{trimmed}'"
            ));
        }
        found_user_allow = true;
    }
    if !found_user_allow {
        return Err(format!(
            "Windows 临时对象未包含当前用户访问条目: '{trimmed}'"
        ));
    }
    Ok(())
}

/// 以私有权限（POSIX `0o700`）原子独占创建隔离临时目录（P1-R6-08）
#[allow(dead_code)]
pub fn create_private_dir_exclusive(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::create_private_dir_exclusive(path)
}

/// 无损切分操作系统 `PATH` 原始字节序列（POSIX 按 `b':'` 保留非 UTF-8 路径，Windows 按 `split_paths`）
pub fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
    os_adapter::split_os_path_bytes(bytes)
}

/// 通过平台原生语义将临时文件原子替换至目标路径（POSIX 使用 `rename(2)`，Windows 使用 `MoveFileExW`，绝不先删除旧目标文件）
pub fn atomic_replace_file(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    os_adapter::atomic_replace_file(src, dst)
}

/// 读取文件或目录自身底层文件系统节点身份（不跟随符号链接与重解析点）
pub fn symlink_file_identity(path: &std::path::Path) -> std::io::Result<FileIdentity> {
    os_adapter::symlink_file_identity(path)
}

/// 跨平台检测路径自身是否为符号链接或 Windows 重解析点（含 Junction、Mount Point 等，绝不跟随链接目标）
pub fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
    os_adapter::is_symlink_or_reparse_point(path)
}

/// 跨平台以不跟随符号链接或重解析点的方式校验常规文件并读取底层身份、硬链接数与只读状态
pub fn inspect_regular_file_nofollow(
    path: &std::path::Path,
) -> std::io::Result<RegularFileNoFollowInfo> {
    os_adapter::inspect_regular_file_nofollow(path)
}

/// 跨平台以不跟随符号链接或重解析点的方式校验常规文件并读取其底层文件节点身份（拒绝目录与一切链接/重解析点）
pub fn open_regular_file_identity_nofollow(
    path: &std::path::Path,
) -> std::io::Result<FileIdentity> {
    os_adapter::open_regular_file_identity_nofollow(path)
}

/// 跨平台以不跟随符号链接与重解析点的方式打开并钉住目录句柄，贯穿写入期间固定目标目录身份
pub fn open_pinned_directory_nofollow(
    path: &std::path::Path,
) -> std::io::Result<PinnedDirectoryHandle> {
    Ok(PinnedDirectoryHandle {
        inner: os_adapter::open_pinned_directory_nofollow(path)?,
    })
}

/// 通过平台原生语义执行原子无覆盖目录交付（macOS `renamex_np(RENAME_EXCL)`、Windows `MoveFileExW(0)`、Linux `renameat2(RENAME_NOREPLACE)`，绝不回退非原子检查再 `fs::rename`）
pub fn rename_dir_no_replace(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    os_adapter::rename_dir_no_replace(from, to)
}

/// 探测指定已存在目录所在实际卷/目录的大小写敏感性（返回 `true` 表示区分大小写，`false` 表示不区分大小写）
pub fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
    os_adapter::is_dir_case_sensitive(dir)
}

/// 非阻塞读取常规文件内容：允许跟随指向普通文件的符号链接，但绝不在 FIFO/命名管道、socket 或设备节点上挂起（RES-R1-P1-11）
pub fn read_regular_file_nonblocking(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    os_adapter::read_regular_file_nonblocking(path)
}

/// 零阻塞元数据核验：若路径存在（含符号链接目标）且既非常规文件也非目录（例如 FIFO/命名管道、socket、字符/块设备），立即返回错误以防后续 Git 子进程或探测永久阻塞（RES-R1-P1-11）
pub fn reject_special_non_regular_entry(path: &std::path::Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(lmeta) => {
            if !lmeta.file_type().is_symlink()
                && !lmeta.file_type().is_file()
                && !lmeta.file_type().is_dir()
            {
                return Err(format!(
                    "Path '{}' is a special non-regular file (FIFO/socket/device)",
                    path.display()
                ));
            }
            if lmeta.file_type().is_symlink() {
                if let Ok(tmeta) = std::fs::metadata(path) {
                    if !tmeta.file_type().is_file() && !tmeta.file_type().is_dir() {
                        return Err(format!(
                            "Symlink '{}' targets a special non-regular file (FIFO/socket/device)",
                            path.display()
                        ));
                    }
                }
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Ok(()),
    }
}

/// 跨平台测试辅助：创建严格指向目标文件的符号链接（Windows 调用 `symlink_file`，绝不静默跳过或退化为目录联接）
pub fn create_file_symlink_for_test(
    target: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    os_adapter::create_file_symlink_for_test(target, link)
}

/// 跨平台测试辅助：创建指向目标目录的符号链接或 Windows 目录重解析点（`mklink /J`，强制 `CREATE_NO_WINDOW`）
pub fn create_dir_reparse_or_symlink_for_test(
    target_dir: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    os_adapter::create_dir_reparse_or_symlink_for_test(target_dir, link)
}

/// 跨平台测试辅助：创建平台特定的非普通特殊文件条目（POSIX 无写端 FIFO；Windows 指向未连接命名管道设备路径的重解析条目）
pub fn create_special_nonregular_entry_for_test(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::create_special_nonregular_entry_for_test(path)
}

/// 跨平台测试辅助：安全清理测试创建的特殊非普通文件条目（不跟随链接目标）
pub fn remove_special_nonregular_entry_for_test(path: &std::path::Path) -> std::io::Result<()> {
    os_adapter::remove_special_nonregular_entry_for_test(path)
}

/// 跨平台测试辅助：核验当前平台底层非阻塞读取与非跟随探测能立即拒绝真实特殊非磁盘设备（POSIX FIFO / Windows `\\.\NUL`）
pub fn verify_nonblocking_special_device_rejection_for_test(
    temp_dir: &std::path::Path,
) -> Result<(), String> {
    os_adapter::verify_nonblocking_special_device_rejection_for_test(temp_dir)
}

/// 解析平台受信任系统绝对路径下的 `curl` 可执行文件（校验存在、规范路径、常规文件与权限安全性，绝不盲信完整宿主 `PATH`）
pub fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
    os_adapter::resolve_trusted_curl_binary()
}

/// 返回供受信任 `curl` 子进程使用的最小受信任系统 `PATH` 环境变量值（不包含任意宿主可写目录）
pub fn trusted_curl_path_env() -> String {
    os_adapter::trusted_curl_path_env()
}

/// 操作系统原生进程内凭据 API 的受控错误分类与数字状态码（零系统诊断原文透传）
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeKeychainError {
    AccessDenied(i32),
    NotFound,
    Unavailable(i32),
    Io(i32),
}

/// 通过操作系统原生进程内凭据 API 写入或覆盖密钥（零子进程、零命令行参数、零环境变量传递）
#[allow(dead_code)]
pub(crate) fn os_keychain_set_secret(
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), NativeKeychainError> {
    os_adapter::keychain_set_secret(service, account, secret)
}

/// 通过操作系统原生进程内凭据 API 读取密钥（零子进程）
#[allow(dead_code)]
pub(crate) fn os_keychain_get_secret(
    service: &str,
    account: &str,
) -> Result<Vec<u8>, NativeKeychainError> {
    os_adapter::keychain_get_secret(service, account)
}

/// 通过操作系统原生进程内凭据 API 删除密钥（零子进程）
#[allow(dead_code)]
pub(crate) fn os_keychain_delete_secret(
    service: &str,
    account: &str,
) -> Result<(), NativeKeychainError> {
    os_adapter::keychain_delete_secret(service, account)
}
