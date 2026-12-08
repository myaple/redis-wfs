//! 52-bit Z-order (Morton) codes over WGS84 and bounding-box range decomposition.
//!
//! Longitude and latitude are each quantized to 26 bits (~0.6 m at the equator) and
//! bit-interleaved. 52-bit integers are exactly representable as IEEE doubles, so the
//! code can be used directly as a Redis sorted-set score. A bounding box decomposes
//! into a small set of contiguous score ranges, each scanned with `ZRANGEBYSCORE`.

use wfs_core::Envelope;

pub const BITS: u32 = 26;
const CELLS: u64 = 1 << BITS;

/// Quantize a longitude to `[0, 2^26)`.
#[inline]
pub fn quantize_x(lon: f64) -> u64 {
    let v = ((lon + 180.0) / 360.0 * CELLS as f64).floor();
    v.clamp(0.0, (CELLS - 1) as f64) as u64
}

/// Quantize a latitude to `[0, 2^26)`.
#[inline]
pub fn quantize_y(lat: f64) -> u64 {
    let v = ((lat + 90.0) / 180.0 * CELLS as f64).floor();
    v.clamp(0.0, (CELLS - 1) as f64) as u64
}

#[inline]
fn spread(mut v: u64) -> u64 {
    v &= 0x3FF_FFFF;
    v = (v | (v << 16)) & 0x0000_FFFF_0000_FFFF;
    v = (v | (v << 8)) & 0x00FF_00FF_00FF_00FF;
    v = (v | (v << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    v = (v | (v << 2)) & 0x3333_3333_3333_3333;
    v = (v | (v << 1)) & 0x5555_5555_5555_5555;
    v
}

#[inline]
fn compact(mut v: u64) -> u64 {
    v &= 0x5555_5555_5555_5555;
    v = (v | (v >> 1)) & 0x3333_3333_3333_3333;
    v = (v | (v >> 2)) & 0x0F0F_0F0F_0F0F_0F0F;
    v = (v | (v >> 4)) & 0x00FF_00FF_00FF_00FF;
    v = (v | (v >> 8)) & 0x0000_FFFF_0000_FFFF;
    v = (v | (v >> 16)) & 0x0000_0000_FFFF_FFFF;
    v
}

/// Morton code for quantized coordinates (x in even bits).
#[inline]
pub fn interleave(x: u64, y: u64) -> u64 {
    spread(x) | (spread(y) << 1)
}

/// Inverse of [`interleave`].
#[inline]
pub fn deinterleave(code: u64) -> (u64, u64) {
    (compact(code), compact(code >> 1))
}

/// Morton code of a lon/lat coordinate.
#[inline]
pub fn encode(lon: f64, lat: f64) -> u64 {
    interleave(quantize_x(lon), quantize_y(lat))
}

/// A contiguous range of codes `[lo, hi]`. `interior` means every point whose code
/// lies in the range is guaranteed to be inside the query envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeRange {
    pub lo: u64,
    pub hi: u64,
    pub interior: bool,
}

#[derive(Clone, Copy)]
struct Cell {
    level: u32,
    x: u64,
    y: u64,
}

impl Cell {
    fn span(&self) -> u64 {
        1u64 << (BITS - self.level)
    }
    fn x_range(&self) -> (u64, u64) {
        let s = self.span();
        (self.x * s, self.x * s + s - 1)
    }
    fn y_range(&self) -> (u64, u64) {
        let s = self.span();
        (self.y * s, self.y * s + s - 1)
    }
    fn code_range(&self) -> (u64, u64) {
        let shift = 2 * (BITS - self.level);
        let prefix = interleave(self.x, self.y);
        (prefix << shift, ((prefix + 1) << shift) - 1)
    }
}

/// Decompose an envelope into at most ~`max_ranges` code ranges (after merging).
pub fn decompose(env: &Envelope, max_ranges: usize) -> Vec<CodeRange> {
    let max_ranges = max_ranges.max(1);
    let (qx0, qx1) = (quantize_x(env.min_x), quantize_x(env.max_x));
    let (qy0, qy1) = (quantize_y(env.min_y), quantize_y(env.max_y));
    // Cells strictly inside the quantized box are guaranteed interior; boundary rows
    // and columns may contain points just outside the real box.
    let inner_x = (qx0 + 1, qx1.saturating_sub(1));
    let inner_y = (qy0 + 1, qy1.saturating_sub(1));
    let classify = |c: &Cell| -> Option<bool> {
        let (cx0, cx1) = c.x_range();
        let (cy0, cy1) = c.y_range();
        if cx1 < qx0 || cx0 > qx1 || cy1 < qy0 || cy0 > qy1 {
            return None; // disjoint
        }
        let interior = cx0 >= inner_x.0 && cx1 <= inner_x.1 && cy0 >= inner_y.0 && cy1 <= inner_y.1;
        Some(interior)
    };

    // Start at the coarsest level where the box spans at most 2x2 cells.
    let extent = (qx1 - qx0).max(qy1 - qy0) + 1;
    let mut level = 0u32;
    while level < BITS && (CELLS >> (level + 1)) >= extent {
        level += 1;
    }
    let s = 1u64 << (BITS - level);
    let mut frontier: Vec<(Cell, bool)> = Vec::new();
    for x in (qx0 / s)..=(qx1 / s) {
        for y in (qy0 / s)..=(qy1 / s) {
            let c = Cell { level, x, y };
            if let Some(i) = classify(&c) {
                frontier.push((c, i));
            }
        }
    }
    // Refine boundary cells level by level while the budget allows.
    loop {
        let boundary = frontier
            .iter()
            .filter(|(c, i)| !i && c.level < BITS)
            .count();
        if boundary == 0 || frontier.len() + boundary * 3 > max_ranges * 4 {
            break;
        }
        let mut next = Vec::with_capacity(frontier.len() + boundary * 3);
        for (c, interior) in frontier {
            if interior || c.level == BITS {
                next.push((c, interior));
                continue;
            }
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let child = Cell {
                    level: c.level + 1,
                    x: c.x * 2 + dx,
                    y: c.y * 2 + dy,
                };
                if let Some(i) = classify(&child) {
                    next.push((child, i));
                }
            }
        }
        frontier = next;
    }
    let mut ranges: Vec<CodeRange> = frontier
        .into_iter()
        .map(|(c, interior)| {
            let (lo, hi) = c.code_range();
            CodeRange { lo, hi, interior }
        })
        .collect();
    ranges.sort_by_key(|r| r.lo);
    // Merge contiguous ranges of the same kind.
    let mut merged: Vec<CodeRange> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match merged.last_mut() {
            Some(m) if m.hi + 1 == r.lo && m.interior == r.interior => m.hi = r.hi,
            _ => merged.push(r),
        }
    }
    // If still over budget, merge neighbours. Gaps become false positives and a merged
    // range is no longer interior, so the cheapest merge is the one that adds the least
    // gap plus demoted interior span (edge/edge merges are preferred).
    while merged.len() > max_ranges {
        let mut best = 0;
        let mut best_cost = u128::MAX;
        for i in 0..merged.len() - 1 {
            let (a, b) = (&merged[i], &merged[i + 1]);
            let mut cost = (b.lo - a.hi) as u128;
            if a.interior {
                cost += (a.hi - a.lo + 1) as u128;
            }
            if b.interior {
                cost += (b.hi - b.lo + 1) as u128;
            }
            if cost < best_cost {
                best_cost = cost;
                best = i;
            }
        }
        let next = merged.remove(best + 1);
        merged[best].hi = next.hi;
        merged[best].interior = false;
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleave_roundtrip() {
        for (x, y) in [
            (0, 0),
            (1, 0),
            (0, 1),
            (CELLS - 1, CELLS - 1),
            (12345, 67890),
        ] {
            assert_eq!(deinterleave(interleave(x, y)), (x, y));
        }
        assert!(encode(180.0, 90.0) < (1u64 << 52));
        assert_eq!(encode(-180.0, -90.0), 0);
    }

    fn brute_force_check(env: Envelope, max: usize) {
        let ranges = decompose(&env, max);
        assert!(ranges.len() <= max, "{} > {max}", ranges.len());
        // Sample a grid of points; points inside the envelope must be covered and
        // points marked interior must be inside.
        let mut rng = 0x1234_5678_9abc_def0u64;
        for _ in 0..20_000 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let lon = env.min_x - 1.0
                + (rng % 1_000_000) as f64 / 1_000_000.0 * (env.max_x - env.min_x + 2.0);
            let lat = env.min_y - 1.0
                + ((rng >> 20) % 1_000_000) as f64 / 1_000_000.0 * (env.max_y - env.min_y + 2.0);
            let code = encode(lon, lat);
            let hit = ranges.iter().find(|r| r.lo <= code && code <= r.hi);
            let inside = env.contains_coord(wfs_core::Coord::new(lon, lat));
            if inside {
                assert!(hit.is_some(), "point ({lon},{lat}) inside but not covered");
            }
            if let Some(r) = hit
                && r.interior
            {
                assert!(
                    inside,
                    "interior range contains outside point ({lon},{lat})"
                );
            }
        }
    }

    #[test]
    fn decomposition_is_sound() {
        brute_force_check(Envelope::new(-10.0, -5.0, 12.0, 7.0), 32);
        brute_force_check(Envelope::new(2.3, 48.8, 2.4, 48.9), 16);
        brute_force_check(Envelope::new(-180.0, -90.0, 180.0, 90.0), 8);
        brute_force_check(Envelope::new(0.0, 0.0, 0.000001, 0.000001), 4);
        brute_force_check(Envelope::new(-100.0, 20.0, -60.0, 50.0), 1);
    }
}
