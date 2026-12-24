//! What a delivery costs the customer and pays the courier, in cents.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tariff {
    pub fee_cents:                i64,
    pub fee_extra_stop_cents:     i64,
    pub courier_cents:            i64,
    pub courier_extra_stop_cents: i64,
}

impl Default for Tariff {
    fn default() -> Self {
        Self {
            fee_cents:                4_900,
            fee_extra_stop_cents:     1_000,
            courier_cents:            3_500,
            courier_extra_stop_cents: 700,
        }
    }
}

impl Tariff {
    pub fn customer_fee(&self, stops: usize) -> i64 {
        self.fee_cents + extra_stops(stops) * self.fee_extra_stop_cents
    }

    pub fn courier_trip(&self, stops: usize) -> i64 {
        self.courier_cents + extra_stops(stops) * self.courier_extra_stop_cents
    }
}

fn extra_stops(stops: usize) -> i64 {
    stops.saturating_sub(1) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_charge_and_pay_more_per_extra_stop() {
        let t = Tariff::default();
        assert_eq!((t.customer_fee(1), t.customer_fee(2)), (4_900, 5_900));
        assert_eq!((t.courier_trip(1), t.courier_trip(2)), (3_500, 4_200));
    }

    #[test]
    fn zero_stops_cost_the_same_as_one() {
        let t = Tariff::default();
        assert_eq!(t.customer_fee(0), t.customer_fee(1));
        assert_eq!(t.courier_trip(0), t.courier_trip(1));
    }
}
