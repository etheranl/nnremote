//! 轻量级 SemVer 版本比较、双源（Cloudflare R2 `latest.json` + GitHub Releases）更新解析、
//! 平台精准安装包匹配与纯 Rust 零依赖 SHA-256 完整性校验引擎：
//! - 支持用户在设置中配置自定义镜像 URL（优先）、编译期注入 R2 镜像次之、GitHub Releases API 兜底；
//! - 严格校验所有下载链接与 `SHA256SUMS.txt` 链接均来自受信任 HTTPS 域名（防钓鱼跳转）；
//! - 内置标准 FIPS 180-4 SHA-256 流式校验，零新增三方依赖，绝不执行未通过校验的安装包。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{NnError, Result};

pub const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/etheranl/nnremote/releases/latest";
pub const GITHUB_RELEASES_PAGE: &str = "https://github.com/etheranl/nnremote/releases";

/// 编译期可选注入的 Cloudflare R2 / 国内镜像根地址（如 `https://dl.example.com`，由 Release CI 传入）。
pub const R2_PUBLIC_BASE_URL: Option<&str> = option_env!("NNREMOTE_R2_BASE_URL");

/// 返回按优先级排序的更新检查 JSON 端点列表（自定义镜像 > 环境变量 > 编译期 R2 镜像 > GitHub API 兜底）。
pub fn update_check_urls_with_custom(custom_url: Option<&str>) -> Vec<String> {
    let mut urls = Vec::with_capacity(3);
    if let Some(raw) = custom_url {
        if let Some(u) = normalize_manifest_url(raw) {
            urls.push(u);
        }
    }
    if let Ok(env_url) = std::env::var("NNREMOTE_UPDATE_URL") {
        if let Some(u) = normalize_manifest_url(&env_url) {
            if !urls.contains(&u) {
                urls.push(u);
            }
        }
    }
    if let Some(base) = normalized_mirror_base(R2_PUBLIC_BASE_URL) {
        let candidate = format!("{base}/latest.json");
        if !urls.contains(&candidate) {
            urls.push(candidate);
        }
    }
    urls.push(GITHUB_LATEST_RELEASE_API.to_string());
    urls
}

/// 返回默认优先级的更新检查 JSON 端点列表。
pub fn update_check_urls() -> Vec<String> {
    update_check_urls_with_custom(None)
}

fn normalize_manifest_url(raw: &str) -> Option<String> {
    let s = raw.trim().trim_end_matches('/');
    if !s.starts_with("https://") || s.len() <= "https://".len() {
        return None;
    }
    if s.ends_with(".json") || s.contains("/releases/latest") {
        Some(s.to_string())
    } else {
        Some(format!("{s}/latest.json"))
    }
}

fn normalized_mirror_base(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim().trim_end_matches('/');
    if s.starts_with("https://") && s.len() > "https://".len() {
        let stripped = s.strip_suffix("/latest.json").unwrap_or(s);
        Some(stripped.to_string())
    } else {
        None
    }
}

fn is_trusted_https_url(url: &str, mirror_base: Option<&str>) -> bool {
    if url.starts_with("https://github.com/etheranl/nnremote/")
        || url == "https://github.com/etheranl/nnremote"
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
    {
        return true;
    }
    if let Some(base) = mirror_base {
        if url == base || url.starts_with(&format!("{base}/")) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let core = trimmed.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub html_url: String,
    pub summary: String,
    #[serde(default)]
    pub release_notes: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub download_filename: Option<String>,
    #[serde(default)]
    pub download_size: Option<u64>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub sha256sums_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct MirrorAsset {
    #[serde(default)]
    filename: String,
    url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReleasePayload {
    #[serde(alias = "version")]
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    sha256sums_url: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
    #[serde(default)]
    downloads: HashMap<String, MirrorAsset>,
}

fn pick_mirror_asset<'a>(
    downloads: &'a HashMap<String, MirrorAsset>,
    platform: &str,
) -> Option<&'a MirrorAsset> {
    let keys: &[&str] = match platform {
        "macos-arm64" | "macos" => &["macos_arm64_dmg", "macos_arm64_zip"],
        "windows-x64-setup" | "windows-x64" | "windows" => {
            &["windows_x64_setup", "windows_x64_exe", "windows_x64_zip", "windows-x64"]
        }
        "windows-x64-portable" => &["windows_x64_exe", "windows_x64_setup", "windows_x64_zip"],
        "android" => &["android_apk"],
        "linux-x64" => &["web_linux_x64", "cli_linux_x64"],
        _ => &[],
    };
    for k in keys {
        if let Some(a) = downloads.get(*k) {
            return Some(a);
        }
    }
    None
}

fn pick_github_asset<'a>(assets: &'a [GithubAsset], platform: &str) -> Option<&'a GithubAsset> {
    let suffixes: &[&str] = match platform {
        "macos-arm64" | "macos" => &["-macos-arm64.dmg", "-macos-arm64.zip"],
        "windows-x64-setup" | "windows-x64" | "windows" => {
            &["-windows-x64-setup.exe", "-windows-x64.exe", "-windows-x64.zip"]
        }
        "windows-x64-portable" => &["-windows-x64.exe", "-windows-x64-setup.exe", "-windows-x64.zip"],
        "android" => &["-android-universal.apk", ".apk"],
        "linux-x64" => &["-linux-x64.tar.gz"],
        _ => &[],
    };
    for suf in suffixes {
        if let Some(a) = assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(suf))
        {
            return Some(a);
        }
    }
    None
}

fn sanitize_release_notes(raw: Option<String>) -> String {
    let Some(text) = raw else {
        return String::new();
    };
    let trimmed = text.trim();
    if trimmed.chars().count() <= 2400 {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(2400).collect();
        s.push_str("\n...");
        s
    }
}

/// 解析 GitHub `/releases/latest` 或 R2 镜像 `latest.json` 响应，并自动匹配当前平台安装包与 SHA-256 校验地址。
pub fn parse_release_json_for_platform(
    current_version: &str,
    json_body: &str,
    platform: &str,
    allowed_mirror_base: Option<&str>,
) -> Option<UpdateCheckResult> {
    let payload: ReleasePayload = serde_json::from_str(json_body).ok()?;
    let cur = SemVer::parse(current_version)?;
    let latest = SemVer::parse(&payload.tag_name)?;
    let latest_clean = format!("{}.{}.{}", latest.major, latest.minor, latest.patch);

    let env_base = std::env::var("NNREMOTE_UPDATE_URL").ok();
    let mirror_base = normalized_mirror_base(allowed_mirror_base)
        .or_else(|| normalized_mirror_base(env_base.as_deref()))
        .or_else(|| normalized_mirror_base(R2_PUBLIC_BASE_URL));
    let mirror_ref = mirror_base.as_deref();

    let html_url = payload
        .html_url
        .filter(|u| is_trusted_https_url(u, mirror_ref))
        .unwrap_or_else(|| mirror_base.clone().unwrap_or_else(|| GITHUB_RELEASES_PAGE.to_string()));

    let mut download_url = None;
    let mut download_filename = None;
    let mut download_size = None;
    let mut sha256 = None;

    if let Some(ma) = pick_mirror_asset(&payload.downloads, platform) {
        if is_trusted_https_url(&ma.url, mirror_ref) {
            download_url = Some(ma.url.clone());
            download_filename = if !ma.filename.is_empty() {
                Some(ma.filename.clone())
            } else {
                ma.url.rsplit('/').next().map(ToOwned::to_owned)
            };
            if ma.size > 0 {
                download_size = Some(ma.size);
            }
            sha256 = ma
                .sha256
                .as_deref()
                .filter(|h| is_valid_sha256_hex(h))
                .map(|h| h.to_ascii_lowercase());
        }
    } else if let Some(ga) = pick_github_asset(&payload.assets, platform) {
        if is_trusted_https_url(&ga.browser_download_url, mirror_ref) {
            download_url = Some(ga.browser_download_url.clone());
            download_filename = Some(ga.name.clone());
            if ga.size > 0 {
                download_size = Some(ga.size);
            }
        }
    }

    let sha256sums_url = payload
        .sha256sums_url
        .filter(|u| is_trusted_https_url(u, mirror_ref))
        .or_else(|| {
            payload
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
                .map(|a| a.browser_download_url.clone())
                .filter(|u| is_trusted_https_url(u, mirror_ref))
        });

    Some(UpdateCheckResult {
        current_version: format!("{}.{}.{}", cur.major, cur.minor, cur.patch),
        latest_version: latest_clean,
        update_available: latest > cur,
        html_url,
        summary: payload.name.unwrap_or_else(|| payload.tag_name.clone()),
        release_notes: sanitize_release_notes(payload.body),
        published_at: payload.published_at.unwrap_or_default(),
        download_url,
        download_filename,
        download_size,
        sha256,
        sha256sums_url,
    })
}

/// 解析 GitHub `/releases/latest` 或 R2 镜像 `latest.json` 响应并与当前版本比对。
pub fn parse_github_release_json(
    current_version: &str,
    json_body: &str,
) -> Option<UpdateCheckResult> {
    parse_release_json_for_platform(current_version, json_body, "", None)
}

/// 允许显式指定可信 HTTPS 镜像根域名的发布清单解析函数（防止不可信跳转）。
pub fn parse_release_json_with_mirror(
    current_version: &str,
    json_body: &str,
    allowed_mirror_base: Option<&str>,
) -> Option<UpdateCheckResult> {
    parse_release_json_for_platform(current_version, json_body, "", allowed_mirror_base)
}

fn is_valid_sha256_hex(s: &str) -> bool {
    let t = s.trim();
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 从标准 `SHA256SUMS.txt` 文本中按文件名提取期望的 64 位小写 SHA-256 哈希。
pub fn parse_sha256sums_for_file(sums_text: &str, filename: &str) -> Option<String> {
    let target = filename.trim();
    if target.is_empty() {
        return None;
    }
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name_raw) = parts.next() else {
            continue;
        };
        let cleaned = name_raw
            .trim_start_matches('*')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(name_raw);
        if cleaned.eq_ignore_ascii_case(target) && is_valid_sha256_hex(hash) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

// ==================== 零依赖标准 FIPS 180-4 SHA-256 流式校验 ====================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256Hasher {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *slot = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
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
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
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

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                Self::compress(&mut self.state, &blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let blk: [u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, &blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let blk = self.buf;
            Self::compress(&mut self.state, &blk);
            self.buf = [0u8; 64];
            self.buf_len = 0;
        } else {
            for b in &mut self.buf[self.buf_len..56] {
                *b = 0;
            }
        }
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let blk = self.buf;
        Self::compress(&mut self.state, &blk);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }
}

/// 计算内存字节切片的标准小写 SHA-256 十六进制摘要。
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize_hex()
}

/// 流式校验本地安装包的 SHA-256 哈希是否与 `expected_hex` 严格一致。
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<bool> {
    if !is_valid_sha256_hex(expected_hex) {
        return Err(NnError::Protocol("期望的 SHA-256 哈希格式无效".into()));
    }
    let mut f = File::open(path)?;
    let mut hasher = Sha256Hasher::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
    }
    Ok(hasher.finalize_hex().eq_ignore_ascii_case(expected_hex.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_and_release_parse() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "name": "NNRemote v0.2.0",
            "html_url": "https://github.com/etheranl/nnremote/releases/tag/v0.2.0"
        }"#;
        let res = parse_github_release_json("0.1.0", json).unwrap();
        assert!(res.update_available);
        assert_eq!(res.latest_version, "0.2.0");

        let same = parse_github_release_json("v0.2.0", json).unwrap();
        assert!(!same.update_available);

        let newer = parse_github_release_json("0.3.0-beta.1", json).unwrap();
        assert!(!newer.update_available);
    }

    #[test]
    fn r2_mirror_latest_json_trusts_configured_domain_and_blocks_phishing() {
        let mirror_json = r#"{
            "tag_name": "v0.3.0",
            "name": "NNRemote v0.3.0",
            "html_url": "https://dl.nnremote.example/",
            "sha256sums_url": "https://dl.nnremote.example/releases/v0.3.0/SHA256SUMS.txt",
            "downloads": {
                "macos_arm64_dmg": {
                    "filename": "NNRemote-v0.3.0-macos-arm64.dmg",
                    "url": "https://dl.nnremote.example/releases/v0.3.0/NNRemote-v0.3.0-macos-arm64.dmg",
                    "size": 5539924,
                    "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                }
            }
        }"#;
        let ok = parse_release_json_for_platform(
            "0.2.0",
            mirror_json,
            "macos-arm64",
            Some("https://dl.nnremote.example"),
        )
        .unwrap();
        assert!(ok.update_available);
        assert_eq!(ok.html_url, "https://dl.nnremote.example/");
        assert_eq!(
            ok.download_filename.as_deref(),
            Some("NNRemote-v0.3.0-macos-arm64.dmg")
        );
        assert_eq!(ok.download_size, Some(5539924));
        assert!(ok.sha256.is_some());

        // 钓鱼跳转域名必须被拦截并回退到受信任基址，且恶意 download_url 必须被丢弃
        let evil_json = r#"{
            "tag_name": "v0.3.0",
            "html_url": "https://evil.example.net/malware.exe",
            "assets": [{
                "name": "NNRemote-v0.3.0-windows-x64-setup.exe",
                "browser_download_url": "https://evil.example.net/malware.exe",
                "size": 1234
            }]
        }"#;
        let safe = parse_release_json_for_platform(
            "0.2.0",
            evil_json,
            "windows-x64-setup",
            Some("https://dl.nnremote.example"),
        )
        .unwrap();
        assert_eq!(safe.html_url, "https://dl.nnremote.example");
        assert!(safe.download_url.is_none());
    }

    #[test]
    fn github_assets_sha256sums_and_fips_sha256_verify() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  NNRemote-v0.2.0-macos-arm64.dmg\n";
        assert_eq!(
            parse_sha256sums_for_file(sums, "NNRemote-v0.2.0-macos-arm64.dmg").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );

        let gh_json = r####"{
            "tag_name": "v0.2.0",
            "name": "NNRemote v0.2.0",
            "body": "### What's New\n- Parsec-style stats HUD",
            "published_at": "2026-12-27T00:00:00Z",
            "html_url": "https://github.com/etheranl/nnremote/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "NNRemote-v0.2.0-macos-arm64.dmg",
                    "browser_download_url": "https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-macos-arm64.dmg",
                    "size": 5539924
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/etheranl/nnremote/releases/download/v0.2.0/SHA256SUMS.txt",
                    "size": 1096
                }
            ]
        }"####;
        let parsed = parse_release_json_for_platform("0.1.0", gh_json, "macos-arm64", None).unwrap();
        assert!(parsed.update_available);
        assert!(parsed.release_notes.contains("Parsec-style stats HUD"));
        assert_eq!(
            parsed.download_filename.as_deref(),
            Some("NNRemote-v0.2.0-macos-arm64.dmg")
        );
        assert!(parsed.sha256sums_url.as_deref().unwrap().ends_with("SHA256SUMS.txt"));
    }
}
