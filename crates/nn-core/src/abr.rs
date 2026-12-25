//! 实时自适应码率与弱网 FEC 冗余控制器（Trendline ABR）：
//! - 借鉴 TailRTC 的 GCC Trendline 与 BBR 最小 RTT 排队延迟梯度思想；
//! - 根据每 250ms 观测到的 `rtt_ms`、最小基准 `min_rtt_ms` 与滞留/丢包事件，实时计算：
//!   1. 目标硬件编码码率 `target_bitrate_bps`（AIMD：拥塞立即乘性回退 70%，健康时平滑爬升 +8%）；
//!   2. 弱网前向纠错冗余比例 `fec_redundancy_pct`（无丢包局域网 0% 零开销，高抖动/丢包公网自动升至 10%～25%）；
//! - 内置 10% 滞回阈值，避免硬件编码器频繁抖动调码率。

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbrReason {
    Initial,
    CongestionBackoff,
    QueueDelayHigh,
    SteadyRampUp,
    Stable,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbrObservation {
    pub rtt_ms: f64,
    /// 本采样窗口内是否发生过流滞留重置（`RESET_STREAM`）或广播滞后（`Lagged`）。
    pub congestion_events: u32,
    /// 本采样窗口内估算丢包率（`0.0..=1.0`，未知可传 `0.0`）。
    pub loss_ratio: f32,
    /// 当前是否走 Relay 中继（中继路径上调更保守）。
    pub is_relay: bool,
    /// 可选：底层 QUIC BBR3 实时估算的路径可持续带宽（bps），存在时用于防超调上限。
    pub bbr_bandwidth_bps: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbrDecision {
    pub target_bitrate_bps: u32,
    pub fec_redundancy_pct: u8,
    pub should_apply: bool,
    pub reason: AbrReason,
}

/// 实时自适应码率与 FEC 决策状态机（每会话或每连接独立实例）。
#[derive(Debug, Clone)]
pub struct AbrController {
    min_bitrate_bps: u32,
    max_bitrate_bps: u32,
    current_bitrate_bps: u32,
    last_applied_bitrate_bps: u32,
    fec_redundancy_pct: u8,
    last_applied_fec_pct: u8,

    min_rtt_ms: Option<f64>,
    ewma_queue_delay_ms: f64,
    prev_queue_delay_ms: f64,
    healthy_streak: u32,
    last_update: Option<Instant>,
    min_interval: Duration,
}

impl Default for AbrController {
    fn default() -> Self {
        Self::new(10_000_000, 1_200_000, 25_000_000)
    }
}

impl AbrController {
    pub fn new(initial_bps: u32, min_bps: u32, max_bps: u32) -> Self {
        let clamped = initial_bps.clamp(min_bps, max_bps);
        Self {
            min_bitrate_bps: min_bps,
            max_bitrate_bps: max_bps,
            current_bitrate_bps: clamped,
            last_applied_bitrate_bps: clamped,
            fec_redundancy_pct: 0,
            last_applied_fec_pct: 0,
            min_rtt_ms: None,
            ewma_queue_delay_ms: 0.0,
            prev_queue_delay_ms: 0.0,
            healthy_streak: 0,
            last_update: None,
            min_interval: Duration::from_millis(200),
        }
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.current_bitrate_bps
    }

    pub fn fec_redundancy_pct(&self) -> u8 {
        self.fec_redundancy_pct
    }

    /// 热更新用户指定的最大码率上限（例如 Parsec/UU 的 10/20/35/50 Mbps 档位；0 表示恢复默认 25 Mbps 自动上限）。
    pub fn set_max_bitrate_bps(&mut self, max_bps: u32) -> u32 {
        let effective_max = if max_bps == 0 {
            25_000_000
        } else {
            max_bps.clamp(self.min_bitrate_bps, 80_000_000)
        };
        self.max_bitrate_bps = effective_max;
        if self.current_bitrate_bps > effective_max {
            self.current_bitrate_bps = effective_max;
        } else if max_bps > 0 && self.current_bitrate_bps < effective_max {
            // 用户显式抬高码率档位时立即拉近目标码率，提供即时清晰度反馈
            self.current_bitrate_bps = (effective_max * 75 / 100).max(self.current_bitrate_bps);
        }
        self.last_applied_bitrate_bps = self.current_bitrate_bps;
        self.current_bitrate_bps
    }

    /// 喂入最新传输层采样，输出是否需要热更新硬件编码器码率与 FEC 冗余度。
    pub fn observe(&mut self, obs: AbrObservation, now: Instant) -> AbrDecision {
        if let Some(last) = self.last_update {
            if now.saturating_duration_since(last) < self.min_interval && obs.congestion_events == 0
            {
                return AbrDecision {
                    target_bitrate_bps: self.current_bitrate_bps,
                    fec_redundancy_pct: self.fec_redundancy_pct,
                    should_apply: false,
                    reason: AbrReason::Stable,
                };
            }
        }
        self.last_update = Some(now);

        let rtt = obs.rtt_ms.max(0.1);
        let base_rtt = match self.min_rtt_ms {
            Some(prev) => {
                // 缓慢遗忘极端低值以适应换路（LAN <-> WAN），实时跟踪新最小 RTT
                let decayed = prev * 1.002;
                let next = decayed.min(rtt);
                self.min_rtt_ms = Some(next);
                next
            }
            None => {
                self.min_rtt_ms = Some(rtt);
                rtt
            }
        };

        let queue_delay_ms = (rtt - base_rtt).max(0.0);
        self.prev_queue_delay_ms = self.ewma_queue_delay_ms;
        self.ewma_queue_delay_ms = 0.7 * self.ewma_queue_delay_ms + 0.3 * queue_delay_ms;
        let trend_rising = self.ewma_queue_delay_ms > self.prev_queue_delay_ms + 2.0;

        // 排队延迟拥塞门限：局域网下 >= 12ms，广域网下 >= 35% base_rtt
        let delay_threshold_ms = (base_rtt * 0.35).max(12.0);
        let severe_loss = obs.loss_ratio >= 0.03;

        let effective_bbr_cap = obs.bbr_bandwidth_bps.filter(|&bw| bw > 0).map(|bw| {
            ((bw * 85) / 100).clamp(self.min_bitrate_bps as u64, self.max_bitrate_bps as u64) as u32
        });

        let reason = if obs.congestion_events > 0 || severe_loss {
            self.healthy_streak = 0;
            let factor = if obs.congestion_events >= 2 || obs.loss_ratio >= 0.08 {
                65
            } else {
                75
            };
            self.current_bitrate_bps = (((self.current_bitrate_bps as u64) * factor) / 100)
                .max(self.min_bitrate_bps as u64) as u32;
            // 弱网丢包/拥塞时拉升 FEC 冗余（最高 25%，覆盖突发丢包）
            let target_fec = if obs.loss_ratio >= 0.10 {
                25
            } else if obs.loss_ratio >= 0.04 || obs.congestion_events >= 2 {
                20
            } else {
                15
            };
            self.fec_redundancy_pct = self.fec_redundancy_pct.max(target_fec).min(25);
            AbrReason::CongestionBackoff
        } else if self.ewma_queue_delay_ms > delay_threshold_ms && trend_rising {
            self.healthy_streak = 0;
            self.current_bitrate_bps = (((self.current_bitrate_bps as u64) * 85) / 100)
                .max(self.min_bitrate_bps as u64) as u32;
            if self.ewma_queue_delay_ms > delay_threshold_ms * 1.5 {
                self.fec_redundancy_pct = self.fec_redundancy_pct.max(10);
            }
            AbrReason::QueueDelayHigh
        } else if self.ewma_queue_delay_ms < (delay_threshold_ms * 0.5) && obs.loss_ratio < 0.005 {
            self.healthy_streak = self.healthy_streak.saturating_add(1);
            if self.healthy_streak >= 2 {
                let mut effective_cap = if obs.is_relay {
                    self.max_bitrate_bps.min(12_000_000)
                } else {
                    self.max_bitrate_bps
                };
                if let Some(bbr_cap) = effective_bbr_cap {
                    effective_cap = effective_cap.min(bbr_cap);
                }
                let step_pct = if obs.is_relay { 105 } else { 108 };
                self.current_bitrate_bps = (((self.current_bitrate_bps as u64) * step_pct) / 100)
                    .min(effective_cap as u64) as u32;
                // 连续 4 个健康周期逐步把 FEC 降回 0%，零带宽浪费
                if self.healthy_streak >= 4 && self.fec_redundancy_pct > 0 {
                    self.fec_redundancy_pct = self.fec_redundancy_pct.saturating_sub(5);
                }
                AbrReason::SteadyRampUp
            } else {
                AbrReason::Stable
            }
        } else {
            AbrReason::Stable
        };

        if let Some(bbr_cap) = effective_bbr_cap {
            if self.current_bitrate_bps > bbr_cap {
                self.current_bitrate_bps = bbr_cap;
            }
        }

        let delta_ratio = (self.current_bitrate_bps as i64 - self.last_applied_bitrate_bps as i64)
            .unsigned_abs() as f64
            / (self.last_applied_bitrate_bps.max(1) as f64);
        let fec_changed = self.fec_redundancy_pct != self.last_applied_fec_pct;
        let should_apply = delta_ratio >= 0.10
            || fec_changed
            || matches!(reason, AbrReason::CongestionBackoff);

        if should_apply {
            self.last_applied_bitrate_bps = self.current_bitrate_bps;
            self.last_applied_fec_pct = self.fec_redundancy_pct;
        }

        AbrDecision {
            target_bitrate_bps: self.current_bitrate_bps,
            fec_redundancy_pct: self.fec_redundancy_pct,
            should_apply,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abr_backs_off_on_queue_spike_and_ramps_up_when_healthy() {
        let mut abr = AbrController::new(10_000_000, 1_500_000, 20_000_000);
        let mut now = Instant::now();

        // 1. 稳定局域网基准 RTT=2ms
        let d0 = abr.observe(
            AbrObservation {
                rtt_ms: 2.0,
                congestion_events: 0,
                loss_ratio: 0.0,
                is_relay: false,
                bbr_bandwidth_bps: None,
            },
            now,
        );
        assert_eq!(d0.fec_redundancy_pct, 0);

        // 2. 模拟 5G/公网排队暴涨 + 丢包 -> 立刻乘性降码率并开启 FEC
        now += Duration::from_millis(250);
        let d1 = abr.observe(
            AbrObservation {
                rtt_ms: 48.0,
                congestion_events: 1,
                loss_ratio: 0.05,
                is_relay: false,
                bbr_bandwidth_bps: None,
            },
            now,
        );
        assert_eq!(d1.reason, AbrReason::CongestionBackoff);
        assert!(d1.should_apply);
        assert!(d1.target_bitrate_bps < 10_000_000);
        assert!(d1.fec_redundancy_pct >= 15);

        // 3. 网络恢复健康 -> 平滑爬升码率并逐步卸下 FEC 冗余
        let after_backoff = d1.target_bitrate_bps;
        for _ in 0..10 {
            now += Duration::from_millis(250);
            abr.observe(
                AbrObservation {
                    rtt_ms: 2.2,
                    congestion_events: 0,
                    loss_ratio: 0.0,
                    is_relay: false,
                    bbr_bandwidth_bps: None,
                },
                now,
            );
        }
        assert!(abr.current_bitrate_bps() > after_backoff);
        assert_eq!(abr.fec_redundancy_pct(), 0);
    }
}
