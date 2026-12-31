pub mod arena;
pub mod markout;
pub mod overfit;
pub mod research;
pub mod stats;
pub mod strategies;

pub use arena::{ArenaSnapshot, LaneSnapshot, StrategyArena};
pub use markout::{
    DEFAULT_MARKOUT_HORIZONS_NS, DEFAULT_MARKOUT_LABELS, FillMarkoutRecord, HorizonMarkoutStats,
    MarkoutBucketSummary, MarkoutSummary, MarkoutTracker,
};
pub use overfit::{
    CscvReport, MultiRegimeSweepReport, MultiTrialDsrSummary, SplitConfig, SweepReport,
    SweepTarget, SweepTrialSummary, TimeSeriesSplit, compute_cscv_pbo, compute_multi_trial_dsr,
    cscv_splits, purged_walk_forward_splits, run_multi_regime_sweep, run_parameter_sweep,
};
pub use research::{
    CaptureSummary, DEFAULT_LATENCIES_US, DEFAULT_MAKER_FEE_GRID_BPS, FeeSweepRow, FeeSweepSeries,
    HorizonIcStats, LatencyDecayRow, LatencyDecaySeries, ResearchConfig, SignalIcReport,
    StrategyRunReport, compare_l1_vs_l5_ofi, make_strategy, run_fee_sweep,
    run_latency_decay_sweep, run_markout_analysis, run_single_strategy, summarize_capture,
};
pub use stats::{
    FeeModel, StatsEngine, StatsSnapshot, compute_dsr, expected_max_sr_benchmark, norm_inv_cdf,
};
pub use strategies::{
    AsParams, AvellanedaStoikovStrategy, Black76GammaScalpStrategy, BottleneckProbe,
    DefensiveMmParams, IchimokuRegimeStrategy, ItoAttribution, KalmanOuStrategy, KalmanParams,
    LiveStrategy, MarketSnapshot, MultiLevelOfi, OfiDefensiveMmStrategy, OfiMicroStrategy,
    OfiParams, StrategyId, run_bottleneck_probe,
};
