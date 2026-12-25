//! 克隆内容校验用流式 SHA-1/SHA-256 哈希与文件摘要工具。

use crate::ipc::AppError;
use std::fs;
use std::io::Read;
use std::path::Path;

/// 纯 Rust 流式 RFC 3174 SHA-1 哈希器（零外部 crate 依赖，O(1) 内存校验 Git blob OID）
pub(super) struct Sha1Hasher {
    pub(super) state: [u32; 5],
    pub(super) block: [u8; 64],
    block_len: usize,
    pub(super) total_len: u64,
}

impl Sha1Hasher {
    pub(super) fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    pub(super) fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                Self::compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut chunk = [0u8; 64];
            chunk.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &chunk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    pub(super) fn finalize_bytes(mut self) -> [u8; 20] {
        let total_bits = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            Self::compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        Self::compress(&mut self.state, &self.block);

        let mut out = [0u8; 20];
        for (idx, word) in self.state.iter().enumerate() {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub(super) fn finalize_hex(self) -> String {
        let digest = self.finalize_bytes();
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(40);
        for b in digest {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }
}

/// 纯 Rust 流式 FIPS 180-4 SHA-256 哈希器（零外部 crate 依赖，O(1) 内存校验文件内容与 SHA-256 Git blob OID）
pub(super) struct Sha256Hasher {
    pub(super) state: [u32; 8],
    pub(super) block: [u8; 64],
    block_len: usize,
    pub(super) total_len: u64,
}

impl Sha256Hasher {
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
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (k_i, w_i) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k_i)
                .wrapping_add(*w_i);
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

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub(super) fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                Self::compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut chunk = [0u8; 64];
            chunk.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &chunk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    pub(super) fn finalize_hex(mut self) -> String {
        let total_bits = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            Self::compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        Self::compress(&mut self.state, &self.block);

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for word in self.state {
            for b in word.to_be_bytes() {
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }
}

/// 流式计算普通文件的 SHA-256 摘要及读取字节数（校验读取过程中文件尺寸未变化）
pub(super) fn sha256_file_stream(path: &Path, expected_len: u64) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 8192];
    let mut total_read = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_read = total_read.saturating_add(n as u64);
    }
    if total_read != expected_len {
        return Err(std::io::Error::other(
            "File size changed while computing content digest",
        ));
    }
    Ok(hasher.finalize_hex())
}

pub(super) fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

/// 基于原始字节计算 Git blob OID（支持 40 位 SHA-1 与 64 位 SHA-256）
pub(super) fn compute_git_blob_oid_from_bytes(
    bytes: &[u8],
    expected_hex_len: usize,
) -> Option<String> {
    let header = format!("blob {}\0", bytes.len());
    match expected_hex_len {
        40 => {
            let mut h = Sha1Hasher::new();
            h.update(header.as_bytes());
            h.update(bytes);
            Some(h.finalize_hex())
        }
        64 => {
            let mut h = Sha256Hasher::new();
            h.update(header.as_bytes());
            h.update(bytes);
            Some(h.finalize_hex())
        }
        _ => None,
    }
}

/// 在阻塞线程执行测试钩子并强制传播 panic 与任务失败（RES-R2-P1-12）：
/// 若钩子内部 `assert!` / `expect!` 触发 panic，直接 `resume_unwind` 冒泡使对应测试立刻失败，绝不静默丢弃 `JoinError`。
pub(super) async fn run_blocking_hook_propagating_panic<F, T>(
    hook: F,
    hook_label: &str,
) -> Result<T, AppError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(hook).await {
        Ok(val) => Ok(val),
        Err(join_err) => {
            if join_err.is_panic() {
                std::panic::resume_unwind(join_err.into_panic());
            }
            Err(AppError::internal_error(format!(
                "Failed joining {hook_label}: {join_err}"
            )))
        }
    }
}

/// 在单一已打开受保护文件句柄上同步计算原始字节 SHA-256 与 Git blob OID（RES-R2-P0-03）：
/// - 同一读取流同步产出 `expected_sha256` 与 `raw_blob_oid`，彻底消除“先校验 OID 再另行读取建立 SHA-256 基线”的等长改写空窗；
/// - 当仓库开启 `core.autocrlf=true` 且原始 OID 不匹配但观测到 CRLF 时，在同一已打开句柄 `seek(0)` 重算 CRLF->LF 归一化 OID，
///   同时强制校验第二遍读取的完整 SHA-256 与第一遍 `expected_sha256` 严格一致，任何并发等长改写均立即拒绝返回 `None`。
pub(super) fn verify_open_worktree_file_and_sha256_sync(
    file: &mut fs::File,
    expected_len: u64,
    expected_oid: &str,
    autocrlf_true: bool,
    mid_stream_hook: Option<&dyn Fn()>,
) -> Option<String> {
    use std::io::{Seek, SeekFrom};

    let expected_hex_len = expected_oid.len();
    if !matches!(expected_hex_len, 40 | 64) {
        return None;
    }

    enum BlobHasher {
        Sha1(Sha1Hasher),
        Sha256(Sha256Hasher),
    }
    impl BlobHasher {
        fn new(hex_len: usize, blob_len: u64) -> Option<Self> {
            let header = format!("blob {blob_len}\0");
            match hex_len {
                40 => {
                    let mut h = Sha1Hasher::new();
                    h.update(header.as_bytes());
                    Some(Self::Sha1(h))
                }
                64 => {
                    let mut h = Sha256Hasher::new();
                    h.update(header.as_bytes());
                    Some(Self::Sha256(h))
                }
                _ => None,
            }
        }
        fn update(&mut self, data: &[u8]) {
            match self {
                Self::Sha1(h) => h.update(data),
                Self::Sha256(h) => h.update(data),
            }
        }
        fn finalize_hex(self) -> String {
            match self {
                Self::Sha1(h) => h.finalize_hex(),
                Self::Sha256(h) => h.finalize_hex(),
            }
        }
    }

    let mut raw_sha256 = Sha256Hasher::new();
    let mut raw_blob = BlobHasher::new(expected_hex_len, expected_len)?;
    let mut buf = [0u8; 8192];
    let mut total_read = 0u64;
    let mut pending_cr = false;
    let mut crlf_norm_len = 0u64;
    let mut saw_crlf = false;
    let mut hook_fired = false;

    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        raw_sha256.update(slice);
        raw_blob.update(slice);
        total_read = total_read.saturating_add(n as u64);
        if autocrlf_true {
            for &b in slice {
                if pending_cr {
                    if b == b'\n' {
                        crlf_norm_len += 1;
                        saw_crlf = true;
                        pending_cr = false;
                        continue;
                    } else {
                        crlf_norm_len += 1;
                        pending_cr = false;
                    }
                }
                if b == b'\r' {
                    pending_cr = true;
                } else {
                    crlf_norm_len += 1;
                }
            }
        }
        if !hook_fired {
            hook_fired = true;
            if let Some(hook) = mid_stream_hook {
                hook();
            }
        }
    }
    if !hook_fired {
        if let Some(hook) = mid_stream_hook {
            hook();
        }
    }
    if pending_cr {
        crlf_norm_len += 1;
    }
    if total_read != expected_len || file.metadata().ok()?.len() != expected_len {
        return None;
    }

    let pass1_sha256 = raw_sha256.finalize_hex();
    if raw_blob.finalize_hex() == expected_oid {
        return Some(pass1_sha256);
    }

    if !autocrlf_true || !saw_crlf {
        return None;
    }

    // 同一已打开句柄 seek(0) 执行 CRLF->LF 归一化验证，并强制核验第二遍原始 SHA-256 与第一遍完全一致
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut pass2_sha256 = Sha256Hasher::new();
    let mut norm_blob = BlobHasher::new(expected_hex_len, crlf_norm_len)?;
    let mut out_chunk = Vec::with_capacity(8192);
    let mut pass2_total_read = 0u64;
    let mut actual_norm_len = 0u64;
    let mut pending_cr2 = false;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        pass2_sha256.update(slice);
        pass2_total_read = pass2_total_read.saturating_add(n as u64);
        out_chunk.clear();
        for &b in slice {
            if pending_cr2 {
                if b == b'\n' {
                    out_chunk.push(b'\n');
                    pending_cr2 = false;
                    continue;
                } else {
                    out_chunk.push(b'\r');
                    pending_cr2 = false;
                }
            }
            if b == b'\r' {
                pending_cr2 = true;
            } else {
                out_chunk.push(b);
            }
        }
        actual_norm_len += out_chunk.len() as u64;
        norm_blob.update(&out_chunk);
    }
    if pending_cr2 {
        actual_norm_len += 1;
        norm_blob.update(b"\r");
    }
    if pass2_total_read != expected_len
        || actual_norm_len != crlf_norm_len
        || pass2_sha256.finalize_hex() != pass1_sha256
    {
        return None;
    }
    if norm_blob.finalize_hex() == expected_oid {
        Some(pass1_sha256)
    } else {
        None
    }
}

/// 在已打开句柄上流式校验文件完整字节长度与 SHA-256 是否与预期精确匹配（供受约束删除回调共用）
pub(super) fn stream_file_matches_sha256_sync(
    file: &mut fs::File,
    expected_len: u64,
    expected_sha256: &str,
) -> std::io::Result<bool> {
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total_read = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_read = total_read.saturating_add(n as u64);
        if total_read > expected_len {
            return Ok(false);
        }
    }
    Ok(total_read == expected_len && hasher.finalize_hex() == expected_sha256)
}
