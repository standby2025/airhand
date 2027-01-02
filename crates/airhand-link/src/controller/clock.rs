//! 用 Ping/Pong 的中点把被控端的视频采集时刻换到本机单调时钟。
//! 两端的零点没有任何关系；只比较同一端两个时刻的差，不拿帧到达时刻当采集时刻。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 控制端对视频采集时钟的估计质量（不是对单向网络时延的测量）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureClockSync {
    /// 当前选用的样本距今多久。
    pub sample_age: Duration,
    /// 网络可能不对称：取该样本往返的一半，加上采样以来的时钟漂移余量。
    pub uncertainty: Duration,
}

// 每秒一个 Ping。保留一小段时间里往返最短的样本，连续几次都没法取样则重新对时。
const WINDOW: Duration = Duration::from_secs(8);
const MAX_GAP: Duration = Duration::from_secs(4);
const MAX_RTT: Duration = Duration::from_millis(250);
const MAX_FRAME_AGE: Duration = Duration::from_secs(5);

/// 与被控端的 InputClock 一样留 1 ms/s 的漂移余量，另加微秒取整的误差。
fn drift(elapsed: Duration) -> Duration {
    elapsed / 1000 + Duration::from_micros(2)
}

#[derive(Clone, Copy)]
struct Sample {
    midpoint: Instant,
    host_us: u64,
    half_rtt: Duration,
}

impl Sample {
    /// 两次测得的时钟差是否能用往返的不对称和时钟漂移解释。
    fn consistent_with(self, old: Self) -> bool {
        let Some(elapsed) = self.midpoint.checked_duration_since(old.midpoint) else {
            return false;
        };
        let Some(delta) = self.host_us.checked_sub(old.host_us) else {
            return false;
        };
        delta > 0
            && elapsed.abs_diff(Duration::from_micros(delta))
                <= self.half_rtt + old.half_rtt + drift(elapsed)
    }
}

#[derive(Default)]
pub(super) struct CaptureClock {
    // 只认本会话刚发的那个 Ping 的一次回应。下一个 Ping 发出时旧样本早已超过 MAX_RTT。
    pending: Option<(u64, Instant)>,
    recent: VecDeque<Sample>,
}

impl CaptureClock {
    pub fn ping(&mut self, t: u64, sent: Instant) {
        self.pending = Some((t, sent));
    }

    pub fn pong(&mut self, t: u64, stamp: Option<(u64, Instant)>) {
        let Some((_, sent)) = self.pending.take_if(|(ping, _)| *ping == t) else {
            return;
        };
        let Some((host_us, received)) = stamp.filter(|(us, _)| *us != 0) else {
            self.recent.clear();
            return;
        };
        let Some(rtt) = received
            .checked_duration_since(sent)
            .filter(|d| *d <= MAX_RTT)
        else {
            return;
        };
        let sample = Sample {
            midpoint: sent + rtt / 2,
            host_us,
            half_rtt: rtt / 2,
        };
        self.recent
            .retain(|old| sample.midpoint.saturating_duration_since(old.midpoint) <= WINDOW);
        if self
            .recent
            .back()
            .is_some_and(|last| sample.midpoint.saturating_duration_since(last.midpoint) > MAX_GAP)
            || self.recent.iter().any(|old| !sample.consistent_with(*old))
        {
            // 休眠、时钟跳变等：不能继续用旧的偏移，也不能立刻相信一个孤立的新值。
            self.recent.clear();
        }
        self.recent.push_back(sample);
    }

    fn best(&self, now: Instant) -> Option<Sample> {
        let latest = *self.recent.back()?;
        if now.checked_duration_since(latest.midpoint)? > MAX_GAP {
            return None;
        }
        // 至少两个相互印证的样本；同样的往返优先用较新的。
        let prior = *self
            .recent
            .iter()
            .rev()
            .skip(1)
            .take_while(|s| now.duration_since(s.midpoint) <= WINDOW)
            .min_by_key(|s| s.half_rtt)?;
        Some(if prior.half_rtt < latest.half_rtt {
            prior
        } else {
            latest
        })
    }

    pub fn sync(&self, now: Instant) -> Option<CaptureClockSync> {
        let best = self.best(now)?;
        let sample_age = now.duration_since(best.midpoint);
        Some(CaptureClockSync {
            sample_age,
            uncertainty: best.half_rtt + drift(sample_age),
        })
    }

    pub fn captured(&self, capture_us: u64, arrived: Instant, now: Instant) -> Option<Instant> {
        let best = self.best(now)?;
        if capture_us == 0 || now.checked_duration_since(arrived)? > MAX_FRAME_AGE {
            return None;
        }
        let delta = Duration::from_micros(capture_us.abs_diff(best.host_us));
        let estimate = if capture_us < best.host_us {
            best.midpoint.checked_sub(delta)?
        } else {
            best.midpoint.checked_add(delta)?
        };
        if estimate > arrived {
            // 单向延迟很小时，中点估计可能稍晚于收齐。仅在误差范围内截到收齐时刻。
            (estimate.duration_since(arrived) <= best.half_rtt + drift(delta)).then_some(arrived)
        } else {
            (arrived.duration_since(estimate) <= MAX_FRAME_AGE).then_some(estimate)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    // 被控端和控制端零点相差很远；bias 是路径不对称带来的取样偏差。
    const REMOTE: u64 = 1 << 50;

    fn sample(clock: &mut CaptureClock, start: Instant, at: u64, half_rtt: u64, bias: i64) {
        let midpoint = start + ms(at);
        clock.ping(at, midpoint - ms(half_rtt));
        let host_us = (REMOTE + at * 1000).checked_add_signed(bias).unwrap();
        clock.pong(at, Some((host_us, midpoint + ms(half_rtt))));
    }

    #[test]
    fn maps_both_sides_of_the_fastest_midpoint_not_the_dispatch_time() {
        let mut clock = CaptureClock::default();
        let start = Instant::now();
        let arrived = start + ms(1180);
        let now = start + ms(1250);
        sample(&mut clock, start, 100, 4, 0);
        assert_eq!(clock.captured(REMOTE + 50_000, arrived, now), None);
        // 新样本往返更长，且去程比回程长 40 ms。不应该把它当成时钟跳变，也不该改用它。
        sample(&mut clock, start, 1100, 40, 20_000);
        assert_eq!(
            clock.sync(now),
            Some(CaptureClockSync {
                sample_age: ms(1150),
                uncertainty: ms(4) + drift(ms(1150)),
            })
        );
        assert_eq!(
            clock.captured(REMOTE + 50_000, arrived, now),
            Some(start + ms(50))
        );
        assert_eq!(
            clock.captured(REMOTE + 1_100_000, arrived, now),
            Some(start + ms(1100))
        );
        sample(&mut clock, start, 2100, 1, 0);
        assert_eq!(clock.sync(start + ms(2120)).unwrap().sample_age, ms(20));
    }

    #[test]
    fn expires_old_minimum_and_reacquires_after_silence_or_a_clock_jump() {
        let mut clock = CaptureClock::default();
        let start = Instant::now();
        sample(&mut clock, start, 100, 1, 0);
        for i in 1..=8 {
            sample(&mut clock, start, 100 + i * 1000, 5, 0);
        }
        assert_eq!(clock.sync(start + ms(8150)).unwrap().sample_age, ms(50));
        let stale = start + ms(13_000);
        assert_eq!(clock.sync(stale), None);
        assert_eq!(clock.captured(REMOTE + 12_999_000, stale, stale), None);
        sample(&mut clock, start, 13_100, 2, 0);
        assert_eq!(clock.sync(start + ms(13_150)), None);
        sample(&mut clock, start, 14_100, 2, 0);
        assert!(clock.sync(start + ms(14_150)).is_some());
        sample(&mut clock, start, 15_100, 2, 100_000);
        assert_eq!(clock.sync(start + ms(15_150)), None);
        sample(&mut clock, start, 16_100, 2, 100_000);
        assert!(clock.sync(start + ms(16_150)).is_some());
        sample(&mut clock, start, 17_100, 2, -3_000_000);
        assert_eq!(clock.sync(start + ms(17_150)), None);
    }

    #[test]
    fn only_a_matching_fresh_pong_with_capture_time_can_sync() {
        let mut clock = CaptureClock::default();
        let start = Instant::now();
        let stamp = Some((REMOTE + 100_000, start + ms(105)));
        clock.pong(1, stamp);
        clock.ping(2, start + ms(95));
        clock.pong(1, stamp);
        clock.pong(2, Some((REMOTE, start))); // 回应比发出还早
        clock.pong(2, stamp); // 重复
        sample(&mut clock, start, 500, 200, 0); // 往返过长
        sample(&mut clock, start, 1100, 5, 0);
        assert_eq!(clock.sync(start + ms(1200)), None);
        sample(&mut clock, start, 2100, 5, 0);
        assert!(clock.sync(start + ms(2200)).is_some());
        clock.ping(3, start + ms(3100));
        clock.pong(3, None);
        assert_eq!(clock.sync(start + ms(3200)), None);
    }

    #[test]
    fn clamps_only_small_future_errors_and_rejects_implausible_frame_times() {
        let mut clock = CaptureClock::default();
        let start = Instant::now();
        sample(&mut clock, start, 6100, 5, 0);
        sample(&mut clock, start, 7100, 5, 0);
        let arrived = start + ms(7200);
        let capture = |us| clock.captured(us, arrived, arrived + ms(50));
        assert_eq!(capture(REMOTE + 7_204_000), Some(arrived));
        assert_eq!(capture(REMOTE + 7_210_000), None);
        assert_eq!(capture(REMOTE + 2_000_000), None);
        assert_eq!(capture(0), None);
        assert_eq!(capture(u64::MAX), None);
        assert_eq!(clock.captured(REMOTE, start + ms(1), arrived), None);
    }
}
