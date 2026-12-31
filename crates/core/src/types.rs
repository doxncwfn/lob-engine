/// Fixed-point parts-per-million scale factor (`10^6`).
pub const SCALE_PPM: i64 = 1_000_000;

/// Fixed-point price represented in integer ticks.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct Price(pub i64);

impl Price {
    #[inline]
    pub const fn ticks(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn checked_add(self, delta: i64) -> Option<Self> {
        match self.0.checked_add(delta) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_sub(self, delta: i64) -> Option<Self> {
        match self.0.checked_sub(delta) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
}

/// Fixed-point quantity represented in integer lots.
///
/// Quantities stored on order book levels must always be strictly positive.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct Qty(pub i64);

impl Qty {
    pub const ZERO: Self = Self(0);

    #[inline]
    pub const fn lots(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    #[inline]
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }
}

/// Compact instrument identifier.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct SymbolId(pub u32);

/// Order book side.
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum Side {
    Bid = 0,
    Ask = 1,
}

impl Side {
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Bid => Self::Ask,
            Self::Ask => Self::Bid,
        }
    }
}

/// Market data venue identifier.
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum Venue {
    BinanceUsdm = 0,
    Hyperliquid = 1,
    Replay = 2,
    Alpaca = 3,
}
