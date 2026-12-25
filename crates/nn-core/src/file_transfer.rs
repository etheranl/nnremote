//! 零信任加密流式文件传输（承载于独立低优先级 `StreamKind::Bulk = 0x06` QUIC 单向流）：
//! - 分块 256 KiB 流式收发，内存恒定 < 512 KiB，不阻塞实时视频与键鼠流；
//! - 端到端增量 BLAKE3 完整性校验 + 临时 `.part` 原子落盘；
//! - 严格文件名净化（防路径穿越 `../`、控制字符与 Windows 保留设备名）与防覆写自动重命名。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tokio::fs::{self, File};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{NnError, Result};
use crate::proto::{write_stream_kind, StreamKind};

pub const FILE_CHUNK_BYTES: usize = 256 * 1024; // 256 KiB
pub const MAX_FILE_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_FILE_TRANSFER_BYTES: u64 = 16 * 1024 * 1024 * 1024; // 16 GiB

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTransferHeader {
    pub transfer_id: u64,
    pub filename: String,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceivedFileInfo {
    pub transfer_id: u64,
    pub filename: String,
    pub saved_path: PathBuf,
    pub total_bytes: u64,
    pub blake3_hex: String,
}

/// 跨平台默认接收目录：`~/Downloads/NNRemote`（若不可用则回退当前临时目录）。
pub fn default_downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(h) = home {
        h.join("Downloads").join("NNRemote")
    } else {
        std::env::temp_dir().join("NNRemoteDownloads")
    }
}

/// 严格文件名净化：彻底杜绝路径穿越、非法字符与 Windows 保留设备名。
pub fn sanitize_filename(raw: &str) -> String {
    // 仅取最后一段路径组件（兼容 POSIX `/` 与 Windows `\`）
    let base = raw
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("");

    let mut cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();

    // 去除首尾空白与尾随点（Windows 不允许文件名以点结尾）
    cleaned = cleaned.trim().trim_end_matches('.').to_string();
    while cleaned.starts_with('.') {
        cleaned.remove(0);
    }

    // 截断超长文件名（按字符安全截断）
    if cleaned.chars().count() > 180 {
        cleaned = cleaned.chars().take(180).collect();
    }

    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "received-file.bin".to_string();
    }

    // 检查 Windows 保留设备名（CON, PRN, AUX, NUL, COM1..9, LPT1..9）
    let stem_upper = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let is_reserved = matches!(
        stem_upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

/// 在目标目录中生成不覆盖已有文件的唯一路径（如 `report (1).pdf`）。
pub fn unique_destination_path(dir: &Path, safe_name: &str) -> PathBuf {
    let candidate = dir.join(safe_name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(safe_name);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("received-file");
    let ext = p.extension().and_then(|e| e.to_str());

    for idx in 1..10_000u32 {
        let alt = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        let path = dir.join(alt);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{stem}-{}", NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed)))
}

/// 将本地文件流式发送到任意异步流（含 `StreamKind::Bulk` 前缀、分块载荷与末尾 32 字节 BLAKE3 校验）。
pub async fn send_file_stream<W: AsyncWrite + Unpin>(
    writer: &mut W,
    source_path: &Path,
    on_progress: impl Fn(u64, u64),
) -> Result<FileTransferHeader> {
    let meta = fs::metadata(source_path).await?;
    if !meta.is_file() {
        return Err(NnError::Protocol(format!(
            "待发送路径不是普通文件: {}",
            source_path.display()
        )));
    }
    let total_bytes = meta.len();
    if total_bytes > MAX_FILE_TRANSFER_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: total_bytes as usize,
            limit: MAX_FILE_TRANSFER_BYTES as usize,
        });
    }
    let raw_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.bin");
    let header = FileTransferHeader {
        transfer_id: NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed),
        filename: sanitize_filename(raw_name),
        total_bytes,
    };

    write_stream_kind(writer, StreamKind::Bulk).await?;
    let hdr_bytes = serde_json::to_vec(&header)?;
    if hdr_bytes.len() > MAX_FILE_HEADER_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: hdr_bytes.len(),
            limit: MAX_FILE_HEADER_BYTES,
        });
    }
    writer.write_all(&(hdr_bytes.len() as u32).to_be_bytes()).await?;
    writer.write_all(&hdr_bytes).await?;

    let mut file = File::open(source_path).await?;
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut hasher = blake3::Hasher::new();
    let mut sent_bytes = 0u64;

    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        writer.write_all(&(n as u32).to_be_bytes()).await?;
        writer.write_all(&buf[..n]).await?;
        sent_bytes += n as u64;
        on_progress(sent_bytes, total_bytes);
    }

    // 结束标记 (chunk_len = 0) + 32 字节 BLAKE3 摘要
    writer.write_all(&0u32.to_be_bytes()).await?;
    writer.write_all(hasher.finalize().as_bytes()).await?;
    writer.flush().await?;
    Ok(header)
}

/// 从已读取 `StreamKind::Bulk` 后的流中接收文件，流式写入 `.part` 并在 BLAKE3 校验通过后原子重命名。
pub async fn receive_file_stream<R: AsyncRead + Unpin>(
    reader: &mut R,
    dest_dir: &Path,
) -> Result<ReceivedFileInfo> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let hdr_len = u32::from_be_bytes(len_buf) as usize;
    if hdr_len == 0 || hdr_len > MAX_FILE_HEADER_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: hdr_len,
            limit: MAX_FILE_HEADER_BYTES,
        });
    }
    let mut hdr_bytes = vec![0u8; hdr_len];
    reader.read_exact(&mut hdr_bytes).await?;
    let header: FileTransferHeader = serde_json::from_slice(&hdr_bytes)?;
    if header.total_bytes > MAX_FILE_TRANSFER_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: header.total_bytes as usize,
            limit: MAX_FILE_TRANSFER_BYTES as usize,
        });
    }

    fs::create_dir_all(dest_dir).await?;
    let safe_name = sanitize_filename(&header.filename);
    let part_path = dest_dir.join(format!(
        ".nnremote-{}-{}.part",
        header.transfer_id,
        NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed)
    ));

    let recv_res: Result<(u64, blake3::Hash)> = async {
        let mut out = File::create(&part_path).await?;
        let mut hasher = blake3::Hasher::new();
        let mut received = 0u64;
        let mut chunk_buf = Vec::new();

        loop {
            let mut clen_buf = [0u8; 4];
            reader.read_exact(&mut clen_buf).await?;
            let clen = u32::from_be_bytes(clen_buf) as usize;
            if clen == 0 {
                break;
            }
            if clen > FILE_CHUNK_BYTES * 2 {
                return Err(NnError::FrameTooLarge {
                    actual: clen,
                    limit: FILE_CHUNK_BYTES * 2,
                });
            }
            if received.saturating_add(clen as u64) > header.total_bytes {
                return Err(NnError::Protocol("接收文件字节数超出声明长度".into()));
            }
            chunk_buf.resize(clen, 0);
            reader.read_exact(&mut chunk_buf).await?;
            hasher.update(&chunk_buf);
            out.write_all(&chunk_buf).await?;
            received += clen as u64;
        }

        let mut expected_hash = [0u8; 32];
        reader.read_exact(&mut expected_hash).await?;
        out.flush().await?;
        drop(out);

        if received != header.total_bytes {
            return Err(NnError::Protocol(format!(
                "文件长度不匹配：期望 {} 字节，实际 {} 字节",
                header.total_bytes, received
            )));
        }
        let actual_hash = hasher.finalize();
        if actual_hash.as_bytes() != &expected_hash {
            return Err(NnError::Protocol("文件 BLAKE3 完整性校验失败".into()));
        }
        Ok((received, actual_hash))
    }
    .await;

    let (received, actual_hash) = match recv_res {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&part_path).await;
            return Err(e);
        }
    };

    let final_path = unique_destination_path(dest_dir, &safe_name);
    fs::rename(&part_path, &final_path).await?;

    Ok(ReceivedFileInfo {
        transfer_id: header.transfer_id,
        filename: final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&safe_name)
            .to_string(),
        saved_path: final_path,
        total_bytes: received,
        blake3_hex: actual_hash.to_hex().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::read_stream_kind;

    #[test]
    fn sanitize_blocks_traversal_and_reserved_names() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(r"C:\Windows\System32\cmd.exe"), "cmd.exe");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("..."), "received-file.bin");
        assert_eq!(sanitize_filename("测试报告 2026.pdf"), "测试报告 2026.pdf");
    }

    #[tokio::test]
    async fn streaming_chunked_file_transfer_verifies_blake3() {
        let tmp = std::env::temp_dir().join(format!(
            "nnremote-ft-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src_dir = tmp.join("src");
        let dst_dir = tmp.join("dst");
        fs::create_dir_all(&src_dir).await.unwrap();

        let src_file = src_dir.join("示例文档.bin");
        // 600 KiB（跨 3 个 256 KiB 分块）
        let content: Vec<u8> = (0..600 * 1024).map(|i| (i % 251) as u8).collect();
        fs::write(&src_file, &content).await.unwrap();

        let (mut tx, mut rx) = tokio::io::duplex(64 * 1024);
        let send_task = tokio::spawn({
            let src = src_file.clone();
            async move { send_file_stream(&mut tx, &src, |_, _| {}).await }
        });

        let kind = read_stream_kind(&mut rx).await.unwrap();
        assert_eq!(kind, StreamKind::Bulk);
        let info = receive_file_stream(&mut rx, &dst_dir).await.unwrap();
        send_task.await.unwrap().unwrap();

        assert_eq!(info.filename, "示例文档.bin");
        assert_eq!(info.total_bytes as usize, content.len());
        let saved = fs::read(&info.saved_path).await.unwrap();
        assert_eq!(saved, content);

        let _ = fs::remove_dir_all(&tmp).await;
    }
}
