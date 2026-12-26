// Standalone correctness + before/after comparison for the lazyfs demand
// scheduler. Builds the real demand.rs (no fuser/network deps) with:
//   rustc --edition 2021 -O experiments/io-round/lazy/demand_bench.rs -o /tmp/demand_bench
//   /tmp/demand_bench

#[path = "../../rust-fs/crates/lazyfs/src/demand.rs"]
mod demand;
use demand::{Demand, St};

fn check(cond: bool, msg: &str) {
    if !cond {
        eprintln!("FAIL: {msg}");
        std::process::exit(1);
    }
}

fn tests() {
    // A multi-chunk demand is admitted together.
    let mut d = Demand::new(vec![St::Missing; 8]);
    check(d.request_range(2, 5), "request_range admits missing chunks");
    check(d.queued() == 4, "four chunks queued at once");
    for c in 2..=5 {
        check(d.state(c) == St::Fetching, "range chunk Fetching");
    }
    check(
        d.state(0) == St::Missing && d.state(6) == St::Missing,
        "no over-fetch",
    );

    // Single-flight: overlapping reads share chunks, no duplicate queue entries.
    check(d.request_range(0, 3), "overlap admitted");
    check(
        d.queued() == 6,
        "overlap queues only new 0,1; 2,3 not duplicated",
    );
    let g = d.pop_group(4).unwrap();
    check(g == vec![2, 3, 4, 5], "FIFO order, merge caps at 4");
    check(
        d.pop_group(4) == Some(vec![0, 1]),
        "overlap pair served after",
    );
}

fn tests2() {
    let mut d = Demand::new(vec![St::Missing; 10]);
    check(d.request_range(2, 5), "request");
    check(d.request_range(0, 3), "overlap");
    check(d.queued() == 6, "0,1 + 2..5 queued once each");
    let g = d.pop_group(4).unwrap();
    check(
        g == vec![2, 3, 4, 5],
        "FIFO order, merge cap 4 and adjacent",
    );
    check(d.inflight() == 4, "inflight counts popped chunks");
    let g = d.pop_group(4).unwrap();
    check(g == vec![0, 1], "overlap pair after");
    check(d.pop_group(4).is_none(), "queue empty");

    // Merge never spans a gap (would transfer bytes nobody requested).
    let mut d = Demand::new(vec![St::Missing; 8]);
    check(d.request_range(1, 1), "one");
    check(d.request_range(4, 4), "four");
    check(d.pop_group(4) == Some(vec![1]), "gap stops merge at 1");
    check(d.pop_group(4) == Some(vec![4]), "next group 4");

    // Cached (Ready) chunks are not queued or fetched again.
    let mut d = Demand::new(vec![St::Ready, St::Missing, St::Ready, St::Missing]);
    check(d.request_range(0, 3), "mixed range");
    check(d.queued() == 2, "only missing chunks queued");
    check(d.pop_group(8) == Some(vec![1]), "ready breaks adjacency");
    check(d.pop_group(8) == Some(vec![3]), "next missing");

    // Failure propagation: a Failed chunk blocks its range before queueing.
    let mut d = Demand::new(vec![St::Missing, St::Failed, St::Missing]);
    check(!d.request_range(0, 2), "failed chunk rejects range");
    check(
        d.queued() == 0,
        "nothing queued when range contains failure",
    );
    check(d.request_range(0, 0), "healthy chunk still requestable");
    let g = d.pop_group(1).unwrap();
    d.complete(&g, &[true]);
    check(d.state(0) == St::Ready, "completed chunk ready");

    // Completion of a group: success and decode/verify failure.
    let mut d = Demand::new(vec![St::Missing; 2]);
    check(d.request_range(0, 1), "pair");
    let g = d.pop_group(2).unwrap();
    check(g == vec![0, 1], "merged pair");
    check(d.inflight() == 2, "inflight 2");
    d.complete(&g, &[true, false]);
    check(d.inflight() == 0, "inflight released");
    check(
        d.state(0) == St::Ready && d.state(1) == St::Failed,
        "per-chunk result",
    );
    check(!d.request_range(0, 1), "later read sees failed chunk");

    // Prefetch is bounded and never double-queues a demanded chunk.
    let mut d = Demand::new(vec![St::Missing; 8]);
    check(d.request_range(3, 3), "demand 3");
    d.prefetch_after(3, 2, 3);
    check(d.queued() == 3, "3 + 2 prefetch");
    check(
        d.state(4) == St::Fetching && d.state(5) == St::Fetching,
        "prefetched",
    );
    check(d.state(6) == St::Missing, "prefetch bound");
    check(d.request_range(4, 4), "re-demand prefetched chunk");
    check(d.queued() == 3, "no duplicate queue entry");
}

fn groups_for(name: &str, chunks: usize, merge: usize, batched: bool) -> Vec<Vec<usize>> {
    // Simulate the read path: old need() loop registers one chunk and waits
    // before the next; new need_range() registers the whole range.
    let mut d = Demand::new(vec![St::Missing; chunks]);
    let mut groups = Vec::new();
    if batched {
        check(d.request_range(0, chunks - 1), name);
        while let Some(g) = d.pop_group(merge) {
            let ok = vec![true; g.len()];
            d.complete(&g, &ok);
            groups.push(g);
        }
    } else {
        for c in 0..chunks {
            check(d.request_range(c, c), name);
            // Old path waits for chunk c before registering c+1, so only one
            // chunk is ever in the queue at a time: merge cannot combine.
            let g = d.pop_group(merge).unwrap();
            let ok = vec![true; g.len()];
            d.complete(&g, &ok);
            groups.push(g);
        }
    }
    groups
}

fn makespan_ms(groups: &[Vec<usize>], workers: usize, rtt_ms: u64, chunk_ms: u64) -> u64 {
    // Greedy list scheduling of groups over workers; each request pays one
    // RTT plus per-chunk decode/verify cost.
    let mut free = vec![0u64; workers.max(1)];
    for g in groups {
        let i = (0..free.len()).min_by_key(|&i| free[i]).unwrap();
        free[i] += rtt_ms + chunk_ms * g.len() as u64;
    }
    free.into_iter().max().unwrap()
}

fn compare(label: &str, chunks: usize, workers: usize, merge: usize, rtt_ms: u64, chunk_ms: u64) {
    let old = groups_for("old", chunks, merge, false);
    let new = groups_for("new", chunks, merge, true);
    let chunks_moved = |g: &[Vec<usize>]| g.iter().map(|x| x.len()).sum::<usize>();
    assert_eq!(chunks_moved(&old), chunks);
    assert_eq!(
        chunks_moved(&new),
        chunks,
        "same demand bytes in both modes"
    );
    // Old path registers chunk c+1 only after chunk c is ready, so workers
    // and merge are effectively idle: the read pays one request per chunk
    // serially. New path admits all chunks, then schedules merged groups over
    // the worker pool.
    let old_ms = chunks as u64 * (rtt_ms + chunk_ms);
    let new_ms = makespan_ms(&new, workers, rtt_ms, chunk_ms);
    println!(
        "{label}: chunks={chunks} workers={workers} merge={merge} | old req={} wall={}ms | new req={} wall={}ms | speedup={:.1}x",
        old.len(), old_ms, new.len(), new_ms, old_ms as f64 / new_ms as f64
    );
}

fn main() {
    tests();
    tests2();
    println!("correctness: OK");
    // Named workloads: a multi-chunk read (e.g. 64 KiB chunks under 128 KiB
    // FUSE reads) with merge/concurrency enabled, and chunk boundaries at 1 MiB.
    compare("multi-chunk 4c w4 m1", 4, 4, 1, 100, 10);
    compare("multi-chunk 8c w4 m4", 8, 4, 4, 100, 10);
    compare("multi-chunk 16c w4 m4", 16, 4, 4, 100, 10);
    compare("single-chunk 1c w4 m4", 1, 4, 4, 100, 10);
}
