//! 轻量级 SemVer 版本比较与双源（Cloudflare R2 `latest.json` + GitHub Releases）更新检测辅助（零网络依赖、可离线单测）：
//! - 各端优先访问国内高速镜像 `latest.json`（编译期注入 `NNREMOTE_R2_BASE_URL` 或运行期 `NNREMOTE_UPDATE_URL`），失败自动回退 GitHub Releases API；
//! - 统一由本模块解析版本号、比对 SemVer 并校验可信 HTTPS 下载页链接（绝不静默执行未验证二进制）。

use serde::{Deserialize, Serialize};

pub const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/etheranl/nnremote/releases/latest";
pub const GITHUB_RELEASES_PAGE: &str = "https://github.com/etheranl/nnremote/releases";

/// 编译期可选注入的 Cloudflare R2 / 国内镜像根地址（如 `https://dl.example.com`，由 Release CI 传入）。
pub const R2_PUBLIC_BASE_URL: Option<&str> = option_env!("NNREMOTE_R2_BASE_URL");

/// 返回按优先级排序的更新检查 JSON 端点列表（国内镜像 `latest.json` 优先，GitHub API 兜底）。
pub fn update_check_urls() -> Vec<String> {
    let mut urls = Vec::with_capacity(2);
    if let Ok(env_url) = std::env::var("NNREMOTE_UPDATE_URL") {
        let trimmed = env_url.trim();
        if trimmed.starts_with("https://") {
            urls.push(trimmed.to_string());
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

fn normalized_mirror_base(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim().trim_end_matches('/');
    if s.starts_with("https://") && s.len() > "https://".len() {
        Some(s.to_string())
    } else {
        None
    }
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
}

#[derive(Debug, Deserialize)]
struct GithubReleasePayload {
    tag_name: String,
    html_url: Option<String>,
    name: Option<String>,
}

/// 解析 GitHub `/releases/latest` 或 R2 镜像 `latest.json` 响应并与当前版本比对。
pub fn parse_github_release_json(
    current_version: &str,
    json_body: &str,
) -> Option<UpdateCheckResult> {
    let runtime_base = std::env::var("NNREMOTE_UPDATE_URL")
        .ok()
        .and_then(|u| u.strip_suffix("/latest.json").map(ToOwned::to_owned));
    let allowed = runtime_base.as_deref().or(R2_PUBLIC_BASE_URL);
    parse_release_json_with_mirror(current_version, json_body, allowed)
}

/// 允许显式指定可信 HTTPS 镜像根域名的发布清单解析函数（防止不可信跳转）。
pub fn parse_release_json_with_mirror(
    current_version: &str,
    json_body: &str,
    allowed_mirror_base: Option<&str>,
) -> Option<UpdateCheckResult> {
    let payload: GithubReleasePayload = serde_json::from_str(json_body).ok()?;
    let cur = SemVer::parse(current_version)?;
    let latest = SemVer::parse(&payload.tag_name)?;
    let latest_clean = format!("{}.{}.{}", latest.major, latest.minor, latest.patch);
    let mirror_base = normalized_mirror_base(allowed_mirror_base);

    let html_url = payload
        .html_url
        .filter(|u| {
            u.starts_with("https://github.com/etheranl/nnremote")
                || mirror_base
                    .as_deref()
                    .is_some_and(|base| u == base || u.starts_with(&format!("{base}/")))
        })
        .unwrap_or_else(|| {
            mirror_base.unwrap_or_else(|| GITHUB_RELEASES_PAGE.to_string())
        });
    Some(UpdateCheckResult {
        current_version: format!("{}.{}.{}", cur.major, cur.minor, cur.patch),
        latest_version: latest_clean,
        update_available: latest > cur,
        html_url,
        summary: payload.name.unwrap_or_else(|| payload.tag_name.clone()),
    })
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
            "html_url": "https://dl.nnremote.example/"
        }"#;
        let ok = parse_release_json_with_mirror(
            "0.2.0",
            mirror_json,
            Some("https://dl.nnremote.example"),
        )
        .unwrap();
        assert!(ok.update_available);
        assert_eq!(ok.html_url, "https://dl.nnremote.example/");

        // 钓鱼跳转域名必须被拦截并回退到受信任基址
        let evil_json = r#"{
            "tag_name": "v0.3.0",
            "html_url": "https://evil.example.net/malware.exe"
        }"#;
        let safe = parse_release_json_with_mirror(
            "0.2.0",
            evil_json,
            Some("https://dl.nnremote.example"),
        )
        .unwrap();
        assert_eq!(safe.html_url, "https://dl.nnremote.example");
    }
}
