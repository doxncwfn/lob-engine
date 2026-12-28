use crate::error::RiskReject;
use crate::order::OrderRequest;
use lob_core::{Price, Side};
use std::sync::atomic::{AtomicBool, Ordering};

const NS_PER_SEC: u128 = 1_000_000_000;
const BPS_DENOM: i128 = 10_000;

/// Lock-free emergency halt flag shared across control plane and engine thread.
#[derive(Default)]
pub struct KillSwitch {
    tripped: AtomicBool,
}

impl KillSwitch {
    #[inline]
    pub const fn new() -> Self {
        Self {
            tripped: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn trip(&self) {
        self.tripped.store(true, Ordering::Release);
    }

    #[inline]
    pub fn reset(&self) {
        self.tripped.store(false, Ordering::Release);
    }

    #[inline]
    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::Acquire)
    }
}

/// Fixed-point pre-trade risk configuration (zero `f64`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RiskConfig {
    pub max_order_qty: i64,
    pub max_position: i64,
    pub max_order_notional: i128,
    pub max_position_notional: i128,
    pub max_mid_deviation_bps: i64,
    pub rate_limit_per_sec: u32,
    pub rate_limit_burst: u32,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            max_order_qty: 100_000,
            max_position: 500_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500, // 5%
            rate_limit_per_sec: 1_000,
            rate_limit_burst: 500,
        }
    }
}

/// Snapshot of current book & OMS exposure passed into the inline risk gate.
#[derive(Copy, Clone, Default, Debug)]
pub struct RiskContext {
    pub mid_x2: Option<i64>,
    pub net_position: i64,
    pub open_bid_qty: i64,
    pub open_ask_qty: i64,
    pub best_own_bid: Option<Price>,
    pub best_own_ask: Option<Price>,
}

/// Pure integer nanosecond token bucket (zero `f64`, zero heap allocations).
#[derive(Copy, Clone, Debug)]
pub struct TokenBucket {
    tokens_ns: u128,
    capacity_ns: u128,
    cost_ns: u128,
    last_ts_ns: u64,
    initialized: bool,
}

impl TokenBucket {
    pub fn new(rate_per_sec: u32, burst: u32) -> Self {
        let rate = u128::from(rate_per_sec.max(1));
        let cost_ns = (NS_PER_SEC / rate).max(1);
        let capacity_ns = cost_ns.saturating_mul(u128::from(burst.max(1)));
        Self {
            tokens_ns: capacity_ns,
            capacity_ns,
            cost_ns,
            last_ts_ns: 0,
            initialized: false,
        }
    }

    #[inline]
    pub fn try_consume(&mut self, now_ns: u64) -> bool {
        if !self.initialized {
            self.last_ts_ns = now_ns;
            self.initialized = true;
        } else {
            let elapsed = u128::from(now_ns.saturating_sub(self.last_ts_ns));
            self.last_ts_ns = self.last_ts_ns.max(now_ns);
            self.tokens_ns = self.tokens_ns.saturating_add(elapsed).min(self.capacity_ns);
        }
        if self.tokens_ns >= self.cost_ns {
            self.tokens_ns -= self.cost_ns;
            true
        } else {
            false
        }
    }
}

/// Inline pre-trade risk gate executed synchronously on the engine hot path.
#[derive(Copy, Clone, Debug)]
pub struct RiskGate {
    config: RiskConfig,
    bucket: TokenBucket,
}

impl RiskGate {
    pub fn new(config: RiskConfig) -> Self {
        let bucket = TokenBucket::new(config.rate_limit_per_sec, config.rate_limit_burst);
        Self { config, bucket }
    }

    #[inline]
    pub fn config(&self) -> &RiskConfig {
        &self.config
    }

    #[inline]
    pub fn check(
        &mut self,
        req: &OrderRequest,
        ctx: &RiskContext,
        kill_switch: &KillSwitch,
        now_ns: u64,
    ) -> Result<(), RiskReject> {
        if kill_switch.is_tripped() {
            return Err(RiskReject::KillSwitchActive);
        }
        if req.qty.0 <= 0 || req.price.0 <= 0 {
            return Err(RiskReject::InvalidOrder);
        }
        if req.qty.0 > self.config.max_order_qty {
            return Err(RiskReject::MaxOrderQtyExceeded);
        }

        // Worst-case projected position if all resting orders on the same side fill.
        let worst_pos = match req.side {
            Side::Bid => i128::from(ctx.net_position)
                .saturating_add(i128::from(ctx.open_bid_qty))
                .saturating_add(i128::from(req.qty.0)),
            Side::Ask => i128::from(ctx.net_position)
                .saturating_sub(i128::from(ctx.open_ask_qty))
                .saturating_sub(i128::from(req.qty.0)),
        };
        if worst_pos.abs() > i128::from(self.config.max_position) {
            return Err(RiskReject::MaxPositionExceeded);
        }

        let order_notional = i128::from(req.price.0).saturating_mul(i128::from(req.qty.0));
        if order_notional > self.config.max_order_notional {
            return Err(RiskReject::MaxNotionalExceeded);
        }
        let proj_pos_notional = worst_pos.abs().saturating_mul(i128::from(req.price.0));
        if proj_pos_notional > self.config.max_position_notional {
            return Err(RiskReject::MaxNotionalExceeded);
        }

        // Fat-finger collar: |2 * price - mid_x2| * 10_000 <= mid_x2 * max_mid_deviation_bps.
        if let Some(mid_x2) = ctx.mid_x2
            && mid_x2 > 0
            && self.config.max_mid_deviation_bps >= 0
        {
            let mid = i128::from(mid_x2);
            let p_x2 = i128::from(req.price.0).saturating_mul(2);
            let dev = (p_x2 - mid).abs();
            let lhs = dev.saturating_mul(BPS_DENOM);
            let rhs = mid.saturating_mul(i128::from(self.config.max_mid_deviation_bps));
            if lhs > rhs {
                return Err(RiskReject::FatFingerCollar);
            }
        }

        // Self-trade prevention against resting own top-of-book orders.
        match req.side {
            Side::Bid => {
                if let Some(own_ask) = ctx.best_own_ask
                    && req.price.0 >= own_ask.0
                {
                    return Err(RiskReject::SelfTradePrevention);
                }
            }
            Side::Ask => {
                if let Some(own_bid) = ctx.best_own_bid
                    && req.price.0 <= own_bid.0
                {
                    return Err(RiskReject::SelfTradePrevention);
                }
            }
        }

        if !self.bucket.try_consume(now_ns) {
            return Err(RiskReject::RateLimitExceeded);
        }

        Ok(())
    }
}
