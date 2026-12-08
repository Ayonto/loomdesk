use std::time::Duration;

const RATES: [u32; 6] = [450, 900, 1800, 3500, 6500, 12000];
const FPS_CAP: [u32; 6] = [12, 18, 24, 30, 45, 120];

pub struct Quality {
    level: usize,
    healthy: Duration,
}
impl Default for Quality {
    fn default() -> Self {
        Self {
            level: RATES.len() - 1,
            healthy: Duration::ZERO,
        }
    }
}
impl Quality {
    pub fn kbps(&self) -> u32 {
        RATES[self.level]
    }
    pub fn fps(&self, limit: u32) -> u32 {
        limit.min(FPS_CAP[self.level])
    }

    /// delivery includes QUIC overhead and audio. Leave headroom when stepping down.
    pub fn update(
        &mut self,
        elapsed: Duration,
        delivery_kbps: u64,
        wait: Duration,
        rtt: Duration,
        base_rtt: Duration,
        loss_fraction: f64,
    ) -> bool {
        let inflated = rtt > base_rtt + Duration::from_millis(30);
        let pressure =
            wait > elapsed / 5 || (inflated && loss_fraction > 0.01) || loss_fraction > 0.05;
        let previous = self.level;
        if pressure {
            self.healthy = Duration::ZERO;
            let budget = delivery_kbps.saturating_mul(80) / 100;
            let affordable = RATES
                .iter()
                .rposition(|&r| u64::from(r) <= budget)
                .unwrap_or(0);
            self.level = self.level.saturating_sub(1).min(affordable);
        } else if !inflated && loss_fraction < 0.01 {
            self.healthy += elapsed;
            if self.healthy >= Duration::from_secs(8) {
                self.level = (self.level + 1).min(RATES.len() - 1);
                self.healthy = Duration::ZERO;
            }
        } else {
            self.healthy = Duration::ZERO;
        }
        self.level != previous
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bandwidth_drop_and_gradual_recovery() {
        let mut q = Quality::default();
        let sec = Duration::from_secs(1);
        let rtt = Duration::from_millis(40);
        assert!(q.update(sec, 5000, sec / 3, rtt, rtt, 0.0));
        assert_eq!((q.kbps(), q.fps(60)), (3500, 30));
        for _ in 0..7 {
            assert!(!q.update(sec, 3500, Duration::ZERO, rtt, rtt, 0.0));
        }
        assert!(q.update(sec, 3500, Duration::ZERO, rtt, rtt, 0.0));
        assert_eq!(q.kbps(), 6500);
    }
}
