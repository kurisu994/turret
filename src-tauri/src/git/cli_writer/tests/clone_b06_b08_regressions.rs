//! b06 前台交互认证分类/优先级与 b08 克隆 stderr PTY / Unpacking objects / 取消退出确认回归测试。
//! 严守隔离红线：全部测试使用独立临时目录、零平台 `#[cfg]` 分支、运行时 Builder（无 Tokio 宏），不触碰真实应用数据。

use super::*;
use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState};
use crate::git::cli_writer::clone_frames::CloneFrameEmitter;
use crate::git::cli_writer::clone_registry::lock_std_mutex;
use crate::ipc::{AppErrorCode, ClonePhase, CloneStreamFrame, CloneTerminalKind, SyncAuthMode};
use crate::platform::{self, ExclusiveTempDir, PlatformTarget};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

fn make_failed_clone_output(stderr_sample: &str) -> CommandOutput {
    CommandOutput {
        status_code: Some(128),
        success: false,
        stdout: Vec::new(),
        stderr: stderr_sample.as_bytes().to_vec(),
        cancelled: false,
        timed_out: false,
        stream_drain_timed_out: false,
    }
}

#[test]
fn b06_foreground_unpromptable_auth_returns_actionable_chinese_guidance_and_keeps_noninteractive_baseline(
) {
    // 1. 前台交互认证模式下遇到无交互终端或缺少系统 Askpass 诊断时，
    //    返回清晰可操作的中文指引，并保留脱敏后的原始诊断，绝不泄露明文凭据
    let foreground_cases = [
        "fatal: could not read Username for 'https://alice:secret_tok_999@example.com/org/repo.git': terminal prompts disabled\n",
        "fatal: could not read Password for 'https://alice@example.com': Device not configured\n",
        "error: unable to read askpass response from '/usr/bin/askpass'\nfatal: could not read Username for 'https://bob:ghp_deadbeef123456@example.com': No such device or address\n",
        "fatal: could not open /dev/tty: No such device or address\n",
        "error: unable to read askpass response from '/usr/local/bin/git-askpass'\n",
    ];
    for stderr_sample in foreground_cases {
        let output = make_failed_clone_output(stderr_sample);
        let err = classify_clone_error_for_mode(&output, "op-b06-fg", None, true);
        assert_eq!(
            err.code,
            AppErrorCode::AuthFailed,
            "前台交互无终端/无 Askpass 诊断应归类为 AuthFailed: {stderr_sample}"
        );
        assert!(err.retryable, "AuthFailed 应保持可重试标记");
        assert_eq!(err.operation_id.as_deref(), Some("op-b06-fg"));
        assert!(
            err.message.contains("系统 Askpass") && err.message.contains("Git Credential Helper"),
            "前台交互认证失败应包含可操作中文指引: {}",
            err.message
        );
        assert!(
            err.message.contains("提前保存该远端凭据"),
            "前台交互认证失败应说明可提前保存凭据: {}",
            err.message
        );
        assert!(
            err.message.contains("原始诊断（已脱敏）"),
            "前台交互认证失败应保留脱敏原始诊断说明: {}",
            err.message
        );
        assert!(!err.message.contains("secret_tok_999"));
        assert!(!err.message.contains("ghp_deadbeef123456"));
        let details_stderr = err
            .details
            .as_ref()
            .and_then(|d| d.get("stderr"))
            .and_then(|v| v.as_str())
            .expect("details.stderr 必须保留脱敏后的原始诊断");
        assert!(!details_stderr.contains("secret_tok_999"));
        assert!(!details_stderr.contains("ghp_deadbeef123456"));
    }

    // 2. 非交互模式（或 D0 隔离模式）必须严格保持基线分类：
    //    2a. 基线已有的认证诊断继续归类为 AuthFailed，且绝不改写为前台中文指引
    for baseline_auth_stderr in [
        "fatal: could not read Username for 'https://example.com/org/repo.git': terminal prompts disabled\n",
        "fatal: could not read Password for 'https://example.com/org/repo.git': Device not configured\n",
        "fatal: Authentication failed for 'https://example.com/org/repo.git/'\n",
        "Permission denied (publickey).\nfatal: Could not read from remote repository.\n",
        "Host key verification failed.\nfatal: Could not read from remote repository.\n",
        "remote: HTTP Basic: Access denied.\n",
        "remote: Invalid username or password.\n",
        "remote: Invalid username or token.\n",
    ] {
        let out = make_failed_clone_output(baseline_auth_stderr);
        let err = classify_clone_error_for_mode(&out, "op-b06-nonint-auth", None, false);
        assert_eq!(
            err.code,
            AppErrorCode::AuthFailed,
            "非交互模式基线认证诊断必须保持 AuthFailed: {baseline_auth_stderr}"
        );
        assert!(err.retryable, "非交互 AuthFailed 必须保持 retryable=true");
        assert!(
            err.message
                .starts_with("Remote authentication failed during git clone:"),
            "非交互模式不应被改写成前台交互指引: {}",
            err.message
        );
        assert!(!err.message.contains("系统 Askpass"));
    }

    //    2b. 非交互模式下独立的 /dev/tty 或 askpass 读取失败必须保持基线 GitCliFailed（保留 retryable=false 与 details.exitCode）
    for baseline_non_auth_stderr in [
        "fatal: could not open /dev/tty: No such device or address\n",
        "error: unable to read askpass response from '/usr/bin/askpass'\n",
        "fatal: cannot open /dev/tty: No such device or address\n",
    ] {
        let out = make_failed_clone_output(baseline_non_auth_stderr);
        let err = classify_clone_error_for_mode(&out, "op-b06-nonint-cli", None, false);
        assert_eq!(
            err.code,
            AppErrorCode::GitCliFailed,
            "非交互模式下独立的无终端/askpass 诊断必须保持基线 GitCliFailed，不得升为 AuthFailed: {baseline_non_auth_stderr}"
        );
        assert!(
            !err.retryable,
            "非交互 GitCliFailed 必须保持 retryable=false: {baseline_non_auth_stderr}"
        );
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("exitCode"))
                .and_then(|v| v.as_i64()),
            Some(128),
            "非交互 GitCliFailed 必须保留 details.exitCode: {baseline_non_auth_stderr}"
        );
    }

    // 3. 前台交互模式下：明确凭据被拒绝（含混合诊断）优先级高于缺少 Askpass 的中文指引
    for explicit_or_mixed_stderr in [
        "fatal: Authentication failed for 'https://example.com/org/repo.git/'\n",
        "Permission denied (publickey).\nfatal: Could not read from remote repository.\n",
        "error: unable to read askpass response from '/usr/bin/askpass'\nfatal: Authentication failed for 'https://example.com/org/repo.git/'\n",
        "fatal: could not open /dev/tty: No such device or address\nPermission denied (publickey).\n",
        "fatal: could not read Username for 'https://example.com': terminal prompts disabled\nremote: HTTP Basic: Access denied.\n",
    ] {
        let out = make_failed_clone_output(explicit_or_mixed_stderr);
        let err = classify_clone_error_for_mode(&out, "op-b06-fg-priority", None, true);
        assert_eq!(err.code, AppErrorCode::AuthFailed);
        assert!(
            err.message
                .starts_with("Remote authentication failed during git clone:"),
            "前台模式下明确凭据被拒绝或混合诊断必须优先保留认证失败结论，不得误报缺少 Askpass 指引: {}",
            err.message
        );
        assert!(
            !err.message.contains("系统 Askpass"),
            "混合诊断命中真实凭据拒绝时不应输出缺少 Askpass 指引: {}",
            err.message
        );
    }
}

#[test]
fn b08_pty_stderr_preserves_raw_bytes_and_streams_unpacking_progress_while_stdout_remains_pipe() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        let tmp = ExclusiveTempDir::new_or_panic("turret-b08-pty-tty");
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let emitter = Arc::new(CloneFrameEmitter::new(
            "op-b08-pty-tty".to_string(),
            move |frame| {
                lock_std_mutex(&frames_cb).push(frame);
            },
        ));

        // 同时验证：
        // 1. stderr 为伪终端（test -t 2 成功）、stdout 保持管道（test ! -t 1 成功）；
        // 2. 包含 \r、\n 与无末尾换行的诊断尾部均逐字节原样到达（\n 绝不被改写为 \r\n，且极短命子进程不丢尾部字节）；
        // 3. Unpacking objects 实时经 CloneStderrIncrementalConsumer 映射至 ClonePhase::Receiving。
        let expected_stderr = concat!(
            "remote: Compressing objects: 100% (62/62), done.\n",
            "Unpacking objects:  25% (16/63)\r",
            "Unpacking objects:  75% (47/63), 12.00 KiB | 4.00 KiB/s\r",
            "Unpacking objects: 100% (63/63), done.\n",
            "tail-diagnostic-without-newline",
        );

        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.current_dir(tmp.path()).arg("-c").arg(
            "test -t 2 && test ! -t 1 && printf 'stdout-pipe-ok\\n' && \
             printf 'remote: Compressing objects: 100%% (62/62), done.\\n' >&2 && \
             printf 'Unpacking objects:  25%% (16/63)\\r' >&2 && \
             printf 'Unpacking objects:  75%% (47/63), 12.00 KiB | 4.00 KiB/s\\r' >&2 && \
             printf 'Unpacking objects: 100%% (63/63), done.\\n' >&2 && \
             printf 'tail-diagnostic-without-newline' >&2",
        );

        let cancel = CancellationToken::new();
        let env_state = EnvFixState::new();
        let mut outcome =
            run_clone_git_command(&env_state, cmd, emitter, &cancel, Duration::from_secs(10))
                .await
                .expect("使用 PTY stderr 执行克隆命令必须成功返回");

        assert!(
            outcome.output.success,
            "子进程 test -t 2 && test ! -t 1 必须成功，stderr={}",
            outcome.output.stderr_lossy()
        );
        assert_eq!(outcome.output.status_code, Some(0));
        assert!(outcome.termination_detail.is_none());
        assert_eq!(
            outcome.resolve_tree_exit_before_cleanup().await,
            CloneProcessTreeExitState::ConfirmedTreeExited
        );
        assert_eq!(outcome.output.stdout, b"stdout-pipe-ok\n");
        assert_eq!(
            outcome.output.stderr,
            expected_stderr.as_bytes(),
            "PTY stderr 必须逐字节保留 \\r、\\n 与无末尾换行诊断（严禁将 \\n 改写为 \\r\\n 或丢失尾部字节）"
        );

        let recorded = lock_std_mutex(&frames).clone();
        let receiving_progress: Vec<(Option<u8>, Option<u64>, Option<u64>)> = recorded
            .iter()
            .filter_map(|frame| match frame {
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Receiving,
                    percent,
                    received,
                    total,
                    ..
                } => Some((*percent, *received, *total)),
                _ => None,
            })
            .collect();
        assert_eq!(
            receiving_progress,
            vec![
                (Some(25), Some(16), Some(63)),
                (Some(75), Some(47), Some(63)),
                (Some(100), Some(63), Some(63)),
            ],
            "PTY stderr 必须将 Unpacking objects 流式映射为 ClonePhase::Receiving"
        );
    });
}

#[test]
fn b08_pty_cancel_confirms_whole_process_tree_exit_and_eof() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        let tmp = ExclusiveTempDir::new_or_panic("turret-b08-pty-cancel");
        let child_pid_file = tmp.path().join("descendant.pid");
        let saw_unpacking = Arc::new(AtomicBool::new(false));
        let saw_unpacking_cb = Arc::clone(&saw_unpacking);
        let cancel = CancellationToken::new();
        let cancel_cb = cancel.clone();

        let emitter = Arc::new(CloneFrameEmitter::new(
            "op-b08-pty-cancel".to_string(),
            move |frame| {
                if let CloneStreamFrame::Progress {
                    phase: ClonePhase::Receiving,
                    ..
                } = frame
                {
                    if !saw_unpacking_cb.swap(true, Ordering::SeqCst) {
                        cancel_cb.cancel();
                    }
                }
            },
        ));

        // 派生后代 sleep 进程同时继承 PTY stderr，先原子写入后代 PID 文件，再发出 Unpacking objects 进度触发取消
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.current_dir(tmp.path())
            .env("DESCENDANT_PID_FILE", &child_pid_file)
            .arg("-c")
            .arg(
                "test -t 2 || exit 42; \
                 sleep 30 & pid=$!; \
                 printf '%s' \"$pid\" > \"${DESCENDANT_PID_FILE}.tmp\" && mv \"${DESCENDANT_PID_FILE}.tmp\" \"$DESCENDANT_PID_FILE\"; \
                 printf 'Unpacking objects:  10%% (6/63)\\r' >&2; \
                 sleep 30",
            );

        let env_state = EnvFixState::new();
        let mut outcome =
            run_clone_git_command(&env_state, cmd, emitter, &cancel, Duration::from_secs(15))
                .await
                .expect("取消中的 PTY 子进程必须干净返回");

        assert!(
            saw_unpacking.load(Ordering::Acquire),
            "触发取消前必须先观测到 Unpacking objects 进度帧"
        );
        assert!(outcome.output.cancelled, "结果必须标记为已取消");
        assert!(
            outcome.termination_detail.is_none(),
            "PTY 取消后不应误报 EIO 读取失败或退出未确认: {:?}",
            outcome.termination_detail
        );
        assert_eq!(
            outcome.resolve_tree_exit_before_cleanup().await,
            CloneProcessTreeExitState::ConfirmedTreeExited,
            "PTY 取消后必须严格确认整棵进程树退出与 EOF"
        );

        let raw_pid = std::fs::read_to_string(&child_pid_file)
            .expect("后代进程 PID 文件必须存在且可读，严禁静默跳过存活断言");
        let desc_pid = raw_pid
            .trim()
            .parse::<u32>()
            .expect("后代进程 PID 文件内容必须可解析为合法 u32 进程号");
        assert!(
            !platform::is_process_alive(desc_pid),
            "取消后持有 PTY stderr 的后代进程 {desc_pid} 必须已终止"
        );
    });
}

#[test]
fn b08_small_repo_real_git_clone_under_pty_streams_intermediate_unpacking_before_completion() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-b08-small-pty");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-b08-small-pty-dest");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-b08-small-pty-data");
        let seed_extra = dest_root.path().join("seed-extra");
        let target_dir = dest_root.path().join("cloned-small");
        let release_flag = dest_root.path().join("release-pack.flag");
        let release_ack = dest_root.path().join("release-pack.ack");

        // 往临时 bare 仓追加 24 个独立高熵小文件（总对象数保持在 30..=90，严格 <= transfer.unpackLimit=100），
        // 避免 zlib 过度压缩导致单块包含全部对象，确保真实 git clone 走逐个 unpack-objects 路径并持续产出递增中间进度
        let run_seed_git = |cwd: &std::path::Path, args: &[&str]| {
            let mut cmd =
                build_isolated_test_git_cmd(&remote.env_state, cwd, args, &remote.iso_envs);
            let out = cmd
                .env("GIT_AUTHOR_NAME", "Turret Unpack Seed")
                .env("GIT_AUTHOR_EMAIL", "unpack-seed@turret.local")
                .env("GIT_AUTHOR_DATE", "1700001000 +0000")
                .env("GIT_COMMITTER_NAME", "Turret Unpack Seed")
                .env("GIT_COMMITTER_EMAIL", "unpack-seed@turret.local")
                .env("GIT_COMMITTER_DATE", "1700001000 +0000")
                .output()
                .expect("执行隔离种子仓库 Git 命令必须成功");
            assert!(
                out.status.success(),
                "种子仓库执行 git {args:?} 失败，stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_seed_git(
            dest_root.path(),
            &[
                "clone",
                remote.bare_dir.to_str().expect("临时 bare 路径应为合法 UTF-8"),
                seed_extra.to_str().expect("临时种子目录路径应为合法 UTF-8"),
            ],
        );
        let batch_dir = seed_extra.join("objects-batch");
        std::fs::create_dir_all(&batch_dir).expect("创建批量测试文件目录必须成功");
        for i in 0..24u32 {
            let mut state = 0x9E37_79B9u32.wrapping_mul(i.wrapping_add(1)) ^ 0xA5A5_5A5A;
            let mut payload = String::with_capacity(2200);
            payload.push_str(&format!("turret-b08-unpack-object-{i:02}\n"));
            for line in 0..32u32 {
                for _ in 0..60 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let ch = b'!' + ((state >> 24) % 90) as u8;
                    payload.push(ch as char);
                }
                payload.push_str(&format!("-{line:02}\n"));
            }
            std::fs::write(batch_dir.join(format!("item-{i:02}.txt")), payload)
                .expect("写入批量测试对象文件必须成功");
        }
        run_seed_git(&seed_extra, &["add", "objects-batch"]);
        run_seed_git(&seed_extra, &["commit", "-m", "添加小仓解包进度测试对象"]);
        run_seed_git(&seed_extra, &["push", "origin", "main"]);

        // 构造临时 `git-remote-testunpack` remote helper（完全遵循标准 Git remote-helper 协议，
        // 内部调用真实 `git fetch-pack --upload-pack=<barrier>`，使 <=100 对象的真实 `git clone`
        // 走真实 `git unpack-objects` 路径而非 `file://` 的 `--keep`/`index-pack` 路径，且零网络端口依赖）。
        // 严格传输屏障协议：
        // - 强制扣留 pack 尾部至少 max(64, 15%) 字节，未收到测试进度回调写入的 release_flag 严禁放行；
        // - 若超时仍未收到 release_flag，包装器直接非零退出失败，绝不自放行；
        // - 收到 release_flag 后先原子写出 release_ack（记录放行时已发/总字节），再继续发送剩余尾部。
        let helper_bin_dir = dest_root.path().join("helper-bin");
        std::fs::create_dir_all(&helper_bin_dir).expect("创建临时 remote helper 目录必须成功");
        let upload_pack_wrapper = helper_bin_dir.join("barrier-upload-pack.sh");
        let wrapper_body = r#"#!/usr/bin/env python3
import os, subprocess, sys, threading, time

release_path = os.environ["TURRET_TEST_RELEASE_FLAG"]
release_ack_path = os.environ["TURRET_TEST_RELEASE_ACK"]
proc = subprocess.Popen(
    ["git-upload-pack", *sys.argv[1:]],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
)

def forward_stdin():
    try:
        while True:
            chunk = os.read(0, 4096)
            if not chunk:
                break
            proc.stdin.write(chunk)
            proc.stdin.flush()
    finally:
        try:
            proc.stdin.close()
        except Exception:
            pass

t = threading.Thread(target=forward_stdin, daemon=True)
t.start()

out = sys.stdout.buffer
def read_exact(stream, n):
    buf = bytearray()
    while len(buf) < n:
        part = stream.read(n - len(buf))
        if not part:
            break
        buf.extend(part)
    return bytes(buf)

def write_band1(data):
    pos = 0
    while pos < len(data):
        seg = data[pos:pos + 512]
        pos += len(seg)
        pkt = f"{len(seg) + 5:04x}".encode("ascii") + b"\x01" + seg
        out.write(pkt)
        out.flush()

def send_pack_with_strict_barrier(raw_pack):
    total_len = len(raw_pack)
    tail_hold = max(64, int(total_len * 0.15))
    if total_len <= tail_hold + 32:
        sys.stderr.write(f"严格传输屏障所需的 pack 数据过小: {total_len}\n")
        sys.stderr.flush()
        proc.kill()
        proc.wait()
        sys.exit(78)

    hold_limit = total_len - tail_hold
    # 先发前 20% 字节，让 git unpack-objects 进入解包循环并启动 1s 延迟进度定时器
    split1 = max(24, min(hold_limit // 4, int(total_len * 0.20)))
    write_band1(raw_pack[:split1])

    cursor = split1
    step = max(64, (hold_limit - split1) // 24)
    deadline = time.monotonic() + 12.0
    time.sleep(1.15)
    while not os.path.exists(release_path) and time.monotonic() < deadline:
        if cursor < hold_limit:
            nxt = min(hold_limit, cursor + step)
            write_band1(raw_pack[cursor:nxt])
            cursor = nxt
            time.sleep(0.18)
        else:
            # 到达扣留上限后严禁发送尾部，持续等待回调释放信号直至超时失败
            time.sleep(0.05)

    if not os.path.exists(release_path):
        sys.stderr.write(
            f"严格传输屏障等待释放信号超时（已发送 {cursor}/{total_len} 字节）\n"
        )
        sys.stderr.flush()
        proc.kill()
        proc.wait()
        sys.exit(79)

    if cursor >= total_len:
        sys.stderr.write(
            f"严格传输屏障不变量被破坏：已发送字节 {cursor} >= 总字节 {total_len}\n"
        )
        sys.stderr.flush()
        proc.kill()
        proc.wait()
        sys.exit(80)

    ack_tmp = release_ack_path + ".tmp"
    with open(ack_tmp, "w", encoding="utf-8") as ack_file:
        ack_file.write(f"released_at={cursor}/{total_len}\n")
    os.replace(ack_tmp, release_ack_path)

    write_band1(raw_pack[cursor:])

pack_packets = []
in_pack_phase = False
barrier_executed = False
while True:
    hdr = read_exact(proc.stdout, 4)
    if len(hdr) < 4:
        if hdr:
            out.write(hdr)
            out.flush()
        break
    pkt_len = int(hdr, 16)
    if pkt_len == 0:
        if in_pack_phase:
            break
        out.write(hdr)
        out.flush()
        continue
    body = read_exact(proc.stdout, pkt_len - 4)
    if body.startswith(b"\x01"):
        in_pack_phase = True
        pack_packets.append(body[1:])
        continue
    if in_pack_phase:
        raw_pack = b"".join(pack_packets)
        pack_packets.clear()
        send_pack_with_strict_barrier(raw_pack)
        barrier_executed = True
        out.write(hdr + body)
        out.flush()
        in_pack_phase = False
        continue

    out.write(hdr + body)
    out.flush()

if pack_packets:
    raw_pack = b"".join(pack_packets)
    pack_packets.clear()
    send_pack_with_strict_barrier(raw_pack)
    barrier_executed = True

if not barrier_executed:
    sys.stderr.write("upload-pack 传输过程中未执行严格传输屏障\n")
    sys.stderr.flush()
    proc.kill()
    proc.wait()
    sys.exit(81)

out.write(b"0000")
out.flush()
sys.exit(proc.wait())
"#;
        std::fs::write(&upload_pack_wrapper, wrapper_body)
            .expect("写入可控传输屏障 upload-pack 脚本必须成功");
        platform::set_executable_permissions(&upload_pack_wrapper)
            .expect("设置 upload-pack 包装脚本可执行权限必须成功");

        let remote_helper = helper_bin_dir.join("git-remote-testunpack");
        let helper_body = r#"#!/usr/bin/env python3
import os, subprocess, sys

url = sys.argv[2]
upload_pack = os.environ["TURRET_TEST_UPLOAD_PACK"]

for raw_line in sys.stdin:
    line = raw_line.strip()
    if line == "capabilities":
        print("fetch")
        print()
        sys.stdout.flush()
    elif line == "list":
        out = subprocess.check_output(["git", "ls-remote", url], text=True)
        for entry in out.splitlines():
            oid, ref = entry.split("\t", 1)
            if ref == "HEAD":
                print("@refs/heads/main HEAD")
            else:
                print(f"{oid} {ref}")
        print()
        sys.stdout.flush()
    elif line.startswith("fetch "):
        for nxt in sys.stdin:
            if not nxt.strip():
                break
        # 显式经真实 git fetch-pack 拉取（不传 --keep，遵循默认 transfer.unpackLimit=100 走真实 unpack-objects）
        subprocess.run(
            ["git", "fetch-pack", f"--upload-pack={upload_pack}", "--all", url],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        print()
        sys.stdout.flush()
    elif line == "":
        break
"#;
        std::fs::write(&remote_helper, helper_body)
            .expect("写入临时 git-remote-testunpack helper 脚本必须成功");
        platform::set_executable_permissions(&remote_helper)
            .expect("设置 git-remote-testunpack 可执行权限必须成功");

        let manager = remote.new_isolated_manager(data_dir.path());
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let intermediate_unpacks = Arc::new(StdMutex::new(Vec::<(u8, u64, u64)>::new()));
        let intermediate_unpacks_cb = Arc::clone(&intermediate_unpacks);
        let release_written = Arc::new(AtomicBool::new(false));
        let release_written_cb = Arc::clone(&release_written);
        let release_flag_cb = release_flag.clone();

        let mut merged_paths = vec![helper_bin_dir.clone()];
        merged_paths.extend(std::env::split_paths(&remote.env_state.merged_path_env()));
        let helper_path_env =
            std::env::join_paths(merged_paths).expect("拼接临时 remote helper PATH 必须成功");

        let options = CloneInternalOptions {
            extra_envs: vec![
                (OsString::from("PATH"), helper_path_env),
                (
                    OsString::from("TURRET_TEST_RELEASE_FLAG"),
                    release_flag.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("TURRET_TEST_RELEASE_ACK"),
                    release_ack.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("TURRET_TEST_UPLOAD_PACK"),
                    upload_pack_wrapper.as_os_str().to_os_string(),
                ),
            ],
            ..CloneInternalOptions::default()
        };

        let resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: format!("testunpack::{}", remote.bare_dir.display()),
                target_path: target_dir.to_string_lossy().into_owned(),
                branch: None,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-b08-small-pty-real-git-barrier".to_string(),
            },
            move |frame| {
                if let CloneStreamFrame::Progress {
                    phase: ClonePhase::Receiving,
                    percent: Some(pct),
                    received: Some(recv),
                    total: Some(total),
                    message: Some(msg),
                    ..
                } = &frame
                {
                    let lower_msg = msg.to_ascii_lowercase();
                    let is_unpacking = lower_msg.contains("unpacking objects")
                        && !lower_msg.contains("receiving objects");
                    if is_unpacking && *pct < 100 && *recv < *total && *total <= 100 {
                        let should_release = {
                            let mut seen = lock_std_mutex(&intermediate_unpacks_cb);
                            if seen.last().is_none_or(|(_, last_recv, _)| *recv > *last_recv) {
                                seen.push((*pct, *recv, *total));
                            }
                            seen.len() >= 2
                        };
                        if should_release && !release_written_cb.load(Ordering::Acquire) {
                            let tmp_release = release_flag_cb.with_extension("tmp");
                            std::fs::write(&tmp_release, b"release")
                                .expect("写入传输屏障释放信号临时文件必须成功");
                            std::fs::rename(&tmp_release, &release_flag_cb)
                                .expect("原子提交传输屏障释放信号必须成功");
                            release_written_cb.store(true, Ordering::Release);
                        }
                    }
                }
                lock_std_mutex(&frames_cb).push(frame);
            },
            options,
        )
        .await
        .expect("带严格传输屏障的小仓真实 PTY 克隆必须成功");

        assert_eq!(resp.terminal_kind, CloneTerminalKind::Completed);
        assert!(target_dir.join(".git").exists());
        assert!(target_dir.join("objects-batch/item-23.txt").exists());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));

        let recorded = lock_std_mutex(&frames).clone();
        let observed_intermediates = lock_std_mutex(&intermediate_unpacks).clone();
        assert!(
            release_written.load(Ordering::Acquire),
            "进度回调必须观测到至少 2 个递增的非最终 Unpacking objects 帧并成功写入释放信号，实际中间帧: {observed_intermediates:?}，全部帧: {recorded:?}"
        );
        assert!(
            observed_intermediates.len() >= 2,
            "传输暂停期间必须收到至少 2 个严格递增的非最终 Unpacking objects 进度帧，实际: {observed_intermediates:?}"
        );
        for pair in observed_intermediates.windows(2) {
            assert!(
                pair[0].1 < pair[1].1 && pair[0].0 <= pair[1].0,
                "非最终 Unpacking objects 进度帧必须严格递增，实际: {observed_intermediates:?}"
            );
        }

        let ack_text = std::fs::read_to_string(&release_ack)
            .expect("upload-pack 屏障必须真实读取释放信号并写出确认标记文件");
        let ack_pair = ack_text
            .trim()
            .strip_prefix("released_at=")
            .expect("释放确认标记必须以 released_at= 开头");
        let (sent_str, total_str) = ack_pair
            .split_once('/')
            .expect("释放确认标记必须包含 已发字节/总字节 格式");
        let sent_bytes = sent_str
            .parse::<usize>()
            .expect("释放确认标记中的已发字节数必须为有效整数");
        let total_bytes = total_str
            .parse::<usize>()
            .expect("释放确认标记中的 pack 总字节数必须为有效整数");
        assert!(
            sent_bytes > 0 && sent_bytes < total_bytes,
            "发送端读取释放信号时必须仍有未发送的 pack 尾部字节，实际: {ack_text}"
        );

        let saw_final_unpack = recorded.iter().any(|frame| {
            matches!(
                frame,
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Receiving,
                    percent: Some(100),
                    received: Some(recv),
                    total: Some(total),
                    message: Some(msg),
                    ..
                } if *recv == *total
                    && *total > 0
                    && *total <= 100
                    && msg.to_ascii_lowercase().contains("unpacking objects")
                    && !msg.to_ascii_lowercase().contains("receiving objects")
            )
        });
        assert!(
            saw_final_unpack,
            "克隆完成时也应观测到 100% 的 Unpacking objects 进度帧，实际帧: {recorded:?}"
        );
    });
}
