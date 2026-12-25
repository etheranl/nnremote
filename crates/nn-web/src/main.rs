use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "nn-web",
    version,
    about = "NNRemote Web Viewer 与标准 WebRTC H.264 网关"
)]
struct Cli {
    /// 监听地址（默认 127.0.0.1:8420；跨手机/平板访问可设为本机局域网或 Tailscale IP）
    #[arg(long, default_value = "127.0.0.1:8420")]
    bind: SocketAddr,

    /// 身份密钥与出站已知主机持久化目录
    #[arg(long, default_value = ".nnremote-web")]
    data_dir: PathBuf,
}

fn parse_log_level(default: tracing::level_filters::LevelFilter) -> tracing::level_filters::LevelFilter {
    let Ok(raw) = std::env::var("RUST_LOG") else {
        return default;
    };
    let mut best: Option<tracing::level_filters::LevelFilter> = None;
    for part in raw.split(',') {
        let token = part.rsplit('=').next().unwrap_or(part).trim();
        let lvl = match token.to_ascii_lowercase().as_str() {
            "off" => Some(tracing::level_filters::LevelFilter::OFF),
            "error" => Some(tracing::level_filters::LevelFilter::ERROR),
            "warn" => Some(tracing::level_filters::LevelFilter::WARN),
            "info" => Some(tracing::level_filters::LevelFilter::INFO),
            "debug" => Some(tracing::level_filters::LevelFilter::DEBUG),
            "trace" => Some(tracing::level_filters::LevelFilter::TRACE),
            _ => None,
        };
        if let Some(l) = lvl {
            best = Some(match best {
                Some(prev) => prev.max(l),
                None => l,
            });
        }
    }
    best.unwrap_or(default)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(parse_log_level(tracing::level_filters::LevelFilter::INFO))
        .init();

    let cli = Cli::parse();
    nn_web::server::serve(cli.bind, cli.data_dir).await
}
