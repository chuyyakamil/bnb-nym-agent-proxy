//! Request shaping for log scans and broadcasts, built on nym-swizzle.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::time::Duration;

use nym_swizzle::{ChunkPlan, Delay, Range, Snap};
use serde_json::Value;

use crate::config::Swizzle;

/// Exponential wait, resampled until it falls inside the configured bounds.
pub fn broadcast_delay(s: &Swizzle) -> Duration {
    Delay::poisson(Duration::from_millis(s.broadcast_delay_poisson_mean_ms))
        .bounds(
            Duration::from_millis(s.broadcast_delay_min_ms),
            Duration::from_millis(s.broadcast_delay_max_ms),
        )
        .sample()
}

/// Half-open chunks covering the inclusive block range `from..=to`. The plan may start
/// below `from`, so results need `merge` to cut them back.
pub fn log_plan(s: &Swizzle, from: u64, to: u64) -> ChunkPlan {
    Range::new(from, to + 1)
        .chunk_size(s.log_chunk_min_blocks..=s.log_chunk_max_blocks)
        .overlap(1..=s.log_chunk_max_overlap)
        .start_jitter(s.log_range_start_jitter)
        .snap_start(Snap::Spacing(s.log_range_grid_spacing))
        .plan()
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum MergeError {
    #[error("upstream returned a malformed log entry")]
    Malformed,
    #[error("chain reorganised during the scan, retry")]
    Reorg,
}

/// Drops entries outside `from..=to`, removes duplicates from overlapping chunks and
/// sorts by block and log index.
pub fn merge(chunks: Vec<Vec<Value>>, from: u64, to: u64) -> Result<Vec<Value>, MergeError> {
    let mut hashes: BTreeMap<u64, String> = BTreeMap::new();
    let mut out: BTreeMap<(u64, u64), Value> = BTreeMap::new();
    for log in chunks.into_iter().flatten() {
        let block = quantity(&log["blockNumber"]).ok_or(MergeError::Malformed)?;
        let index = quantity(&log["logIndex"]).ok_or(MergeError::Malformed)?;
        let hash = log["blockHash"].as_str().ok_or(MergeError::Malformed)?;
        if !(from..=to).contains(&block) {
            continue;
        }
        match hashes.entry(block) {
            Entry::Vacant(e) => {
                e.insert(hash.to_string());
            }
            Entry::Occupied(e) if e.get() != hash => return Err(MergeError::Reorg),
            Entry::Occupied(_) => {}
        }
        out.entry((block, index)).or_insert(log);
    }
    Ok(out.into_values().collect())
}

pub fn quantity(v: &Value) -> Option<u64> {
    u64::from_str_radix(v.as_str()?.strip_prefix("0x")?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn log(block: u64, index: u64, hash: &str) -> Value {
        json!({"blockNumber": format!("{block:#x}"), "logIndex": format!("{index:#x}"), "blockHash": hash})
    }

    #[test]
    fn overlap_is_deduplicated_and_ordered() {
        let got = merge(
            vec![
                vec![log(12, 0, "c"), log(11, 1, "b")],
                vec![
                    log(9, 0, "z"),
                    log(10, 0, "a"),
                    log(11, 0, "b"),
                    log(11, 1, "b"),
                ],
            ],
            10,
            12,
        )
        .unwrap();
        assert_eq!(
            got,
            [
                log(10, 0, "a"),
                log(11, 0, "b"),
                log(11, 1, "b"),
                log(12, 0, "c")
            ]
        );
    }

    #[test]
    fn reorg_and_garbage_are_errors() {
        let reorg = vec![vec![log(10, 0, "a")], vec![log(10, 1, "b")]];
        assert_eq!(merge(reorg, 0, 20), Err(MergeError::Reorg));
        assert_eq!(
            merge(vec![vec![json!({})]], 0, 20),
            Err(MergeError::Malformed)
        );
    }

    #[test]
    fn plan_covers_the_range_on_grid() {
        let s = Swizzle::default();
        for _ in 0..200 {
            let plan = log_plan(&s, 100_000, 105_000);
            assert_eq!(plan.start() % s.log_range_grid_spacing, 0);
            assert!(plan.start() <= 100_000 && plan.end() == 105_001);
            for w in plan.chunks().windows(2) {
                assert!(w[1].0 < w[0].1, "gap or no overlap: {w:?}");
            }
        }
    }

    #[test]
    fn delay_stays_in_bounds() {
        let s = Swizzle::default();
        for _ in 0..1000 {
            let ms = broadcast_delay(&s).as_millis() as u64;
            assert!((s.broadcast_delay_min_ms..=s.broadcast_delay_max_ms).contains(&ms));
        }
    }
}
