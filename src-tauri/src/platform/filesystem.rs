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

    fn validate_child_name(name: &str) -> std::io::Result<()> {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned directory child entry name must be a single safe filename",
            ));
        }
        Ok(())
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
        let lossy = name.to_string_lossy();
        if lossy.contains('/') || lossy.contains('\\') || lossy.contains('\0') {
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
