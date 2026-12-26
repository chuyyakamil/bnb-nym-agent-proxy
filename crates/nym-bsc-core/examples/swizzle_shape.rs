//! Prints samples of the request shaping as JSON lines. No network.
//! Usage: swizzle_shape [count] [from] [to]

use nym_bsc_core::config::Swizzle;
use nym_bsc_core::logs::{broadcast_delay, log_plan};
use serde_json::json;

fn main() {
    let args: Vec<u64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("arguments are numbers"))
        .collect();
    let arg = |i: usize, default| args.get(i).copied().unwrap_or(default);
    let (count, from, to) = (arg(0, 10), arg(1, 1_000_000), arg(2, 1_005_000));
    let settings = Swizzle::default();
    for _ in 0..count {
        let ms = broadcast_delay(&settings).as_millis() as u64;
        println!("{}", json!({"kind": "broadcast_delay", "ms": ms}));
        let chunks: Vec<_> = log_plan(&settings, from, to)
            .map(|(a, b)| [a, b - 1])
            .collect();
        println!(
            "{}",
            json!({"kind": "log_plan", "from": from, "to": to, "chunks": chunks})
        );
    }
}
