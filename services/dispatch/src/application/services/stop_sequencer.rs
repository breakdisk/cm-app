//! The order a rider visits a batch's stops in.

use logisticos_types::Coordinates;

pub trait StopSequencer: Send + Sync {
    /// Indices of `stops`, in visiting order, starting from `origin`.
    fn order(&self, origin: Coordinates, stops: &[Coordinates]) -> Vec<usize>;
}

/// Straight-line nearest neighbour. Enough for a pilot batch of 24 stops.
pub struct NearestNeighbour;

impl StopSequencer for NearestNeighbour {
    fn order(&self, origin: Coordinates, stops: &[Coordinates]) -> Vec<usize> {
        let mut left: Vec<usize> = (0..stops.len()).collect();
        let mut here = origin;
        let mut out = Vec::with_capacity(stops.len());
        while let Some((pos, &next)) = left.iter().enumerate().min_by(|(_, &a), (_, &b)| {
            here.distance_km(&stops[a]).total_cmp(&here.distance_km(&stops[b]))
        }) {
            left.remove(pos);
            here = stops[next];
            out.push(next);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(lat: f64) -> Coordinates {
        Coordinates { lat, lng: 121.0 }
    }

    #[test]
    fn visits_the_nearest_unvisited_stop_next_starting_from_the_store() {
        let stops = [at(14.9), at(14.1), at(14.3), at(14.2)];
        assert_eq!(NearestNeighbour.order(at(14.0), &stops), vec![1, 3, 2, 0]);
        assert!(NearestNeighbour.order(at(14.0), &[]).is_empty());
    }
}
