//! Pure Graphite render-grid geometry policy.
//!
//! This dependency-free crate is the mechanically translated pure core for
//! `DROP-API-02` (query grid and null padding) and `DROP-TIME-03` (future
//! render clipping) in the Graphite API. ClickHouse fetching, JSON encoding,
//! and `f64` bucket averaging stay in `graphite-api-rs`; the integer grid
//! geometry lives here so Charon/Aeneas can translate it to Lean.

/// Maximum number of grid points a single render may produce.
pub const MAX_DATA_POINTS: usize = 100_000;

/// An aligned render window: `from` is the exclusive aligned lower bound,
/// `until` the inclusive aligned upper bound, and grid slots are
/// `k * step` in `(from, until]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: i64,
    pub until: i64,
    pub step: u64,
}

impl Window {
    /// Number of grid slots in `(from, until]`.
    pub fn slot_count(&self) -> usize {
        if self.until <= self.from || self.step == 0 {
            return 0;
        }
        (((self.until - self.from) as u64) / self.step) as usize
    }
}

/// Why `align_window` rejected a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignError {
    RangeTooLong { range: i64, limit: i64 },
    TooManyPoints,
}

fn div_ceil_u64(value: u64, divisor: u64) -> u64 {
    let quotient = value / divisor;
    if value % divisor == 0 {
        quotient
    } else {
        quotient + 1
    }
}

/// Floor division for a positive divisor, matching Rust `i64::div_euclid`.
fn floor_div(left: i64, right: i64) -> i64 {
    let quotient = left / right;
    let remainder = left % right;
    if remainder < 0 {
        quotient - 1
    } else {
        quotient
    }
}

/// Align a `from`/`until` pair to the query grid and apply bounds.
pub fn align_window(
    from: i64,
    until: i64,
    default_step_seconds: u64,
    max_data_points: Option<u64>,
    max_range_seconds: i64,
) -> Result<Window, AlignError> {
    let start = if from < until { from } else { until };
    let mut end = if from > until { from } else { until };
    let default_step = if default_step_seconds < 1 {
        1
    } else {
        default_step_seconds
    };
    if end <= start {
        end = start + default_step as i64;
    }
    if end - start > max_range_seconds {
        return Err(AlignError::RangeTooLong {
            range: end - start,
            limit: max_range_seconds,
        });
    }
    let mut step = default_step;
    if let Some(max_points) = max_data_points {
        if max_points > 0 {
            let range = (end - start) as u64;
            let needed = div_ceil_u64(range, max_points);
            let aligned = div_ceil_u64(needed, step) * step;
            if aligned > step {
                step = aligned;
            }
        }
    }
    let step_i = step as i64;
    let aligned_from = floor_div(start, step_i) * step_i;
    let mut aligned_until = floor_div(end, step_i) * step_i;
    if aligned_until <= aligned_from {
        aligned_until = aligned_from + step_i;
    }
    let slots = (((aligned_until - aligned_from) as u64) / step) as usize;
    if slots > MAX_DATA_POINTS {
        return Err(AlignError::TooManyPoints);
    }
    Ok(Window {
        from: aligned_from,
        until: aligned_until,
        step,
    })
}

/// Smallest `step`-aligned timestamp greater than or equal to `ts`.
pub fn align_up(ts: i64, step: u64) -> i64 {
    let step_i = step as i64;
    let floored = floor_div(ts, step_i) * step_i;
    if floored < ts {
        floored + step_i
    } else {
        floored
    }
}

/// The full aligned grid geometry for `(from, until]` at `step`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridGeometry {
    /// First grid slot, `from + step`.
    pub start: i64,
    /// Exclusive end, `start + slots * step`.
    pub end: i64,
    pub step: u64,
    pub slots: usize,
}

/// Compute the grid extent for a render query, or `None` when the window is
/// empty/invalid or exceeds `MAX_DATA_POINTS`.
pub fn grid_geometry(from: i64, until: i64, step: u64) -> Option<GridGeometry> {
    if until <= from || step == 0 {
        return None;
    }
    let start = match from.checked_add(step as i64) {
        Some(start) => start,
        None => return None,
    };
    if start > until {
        return None;
    }
    let slots = ((((until - start) as u64) / step) as usize) + 1;
    if slots > MAX_DATA_POINTS {
        return None;
    }
    Some(GridGeometry {
        start,
        end: start + (slots as i64) * (step as i64),
        step,
        slots,
    })
}

/// Bucket key for a stored point, or `None` when the point is outside the
/// render window `(from, until]` or its aligned bucket falls outside it.
pub fn bucket_for_point(timestamp: i64, from: i64, until: i64, step: u64) -> Option<i64> {
    if timestamp <= from || timestamp > until {
        return None;
    }
    let bucket = align_up(timestamp, step);
    let start = from + step as i64;
    if bucket < start || bucket > until {
        return None;
    }
    Some(bucket)
}

/// Contract `DROP-TIME-03`: render queries never extend past the reference
/// `now`, so future-dated samples cannot be visible.
pub fn clamp_until(until: i64, reference_now: i64) -> i64 {
    if until > reference_now {
        reference_now
    } else {
        until
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_windows_like_the_renderer() {
        let window = align_window(-240, 0, 60, None, 86_400).unwrap();
        assert_eq!(window, Window { from: -240, until: 0, step: 60 });
        assert_eq!(window.slot_count(), 4);
        let window = align_window(61, 281, 60, None, 86_400).unwrap();
        assert_eq!((window.from, window.until), (60, 240));
        let window = align_window(250, 290, 60, None, 86_400).unwrap();
        assert_eq!((window.from, window.until), (240, 300));
        assert_eq!(align_window(0, 0, 60, None, 86_400).unwrap().until, 60);
        assert_eq!(
            align_window(0, 1000, 60, None, 100),
            Err(AlignError::RangeTooLong { range: 1000, limit: 100 })
        );
    }

    #[test]
    fn computes_grid_geometry_and_buckets() {
        let grid = grid_geometry(-300, 0, 60).unwrap();
        assert_eq!(grid.start, -240);
        assert_eq!(grid.end, 60);
        assert_eq!(grid.slots, 5);
        assert_eq!(bucket_for_point(-300, -300, 0, 60), None);
        assert_eq!(bucket_for_point(-240, -300, 0, 60), Some(-240));
        assert_eq!(bucket_for_point(-181, -300, 0, 60), Some(-180));
        assert_eq!(bucket_for_point(1, -300, 0, 60), None);
        assert_eq!(grid_geometry(0, 0, 60), None);
        assert_eq!(align_up(-181, 60), -180);
        assert_eq!(align_up(-180, 60), -180);
    }

    #[test]
    fn clamps_future_until_bounds() {
        assert_eq!(clamp_until(500, 1000), 500);
        assert_eq!(clamp_until(1500, 1000), 1000);
    }
}
