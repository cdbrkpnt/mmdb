//! Ad-hoc read-path timing: 10k random point reads after flush over 100k keys.
//! Run with `cargo test -p mmdb-kernel --test perf -- --nocapture` to see numbers.

use mmdb_kernel::{Durability, Store, StoreOptions, WriteBatch};

#[test]
fn point_reads_after_flush_timing() {
    let dir = std::env::temp_dir().join(format!("mmdb-perf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir, StoreOptions { l0_compaction_trigger: 1000, ..Default::default() }).unwrap();
    let n = 100_000u64;
    for chunk in 0..(n / 1000) {
        let mut wb = WriteBatch::new();
        for i in 0..1000u64 {
            let k = chunk * 1000 + i;
            wb.put(format!("user:{k:08}").into_bytes(), format!("{{\"id\":{k},\"name\":\"user {k}\",\"score\":{}}}", k % 97).into_bytes());
        }
        store.write(&wb, chunk + 1, Durability::None).unwrap();
    }
    store.flush().unwrap();
    assert_eq!(store.stats().memtable_bytes, 0);
    let mut x: u64 = 0x9E3779B97F4A7C15;
    let mut keys = Vec::with_capacity(10_000);
    for _ in 0..10_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        keys.push(format!("user:{:08}", x % n).into_bytes());
    }
    // warm
    for k in keys.iter().take(1000) {
        store.get(k, u64::MAX).unwrap().unwrap();
    }
    let t = std::time::Instant::now();
    for k in &keys {
        assert!(store.get(k, u64::MAX).unwrap().is_some());
    }
    let el = t.elapsed();
    println!(
        "point reads after flush: {} reads in {:?} = {:.0} ops/s, {:.1} us/op",
        keys.len(),
        el,
        keys.len() as f64 / el.as_secs_f64(),
        el.as_micros() as f64 / keys.len() as f64
    );
    let t = std::time::Instant::now();
    let all = store.scan(b"user:", b"user;", u64::MAX).unwrap().collect_all().unwrap();
    println!("full scan of {} entries in {:?}", all.len(), t.elapsed());
    assert_eq!(all.len() as u64, n);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
