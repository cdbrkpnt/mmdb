//! Crash-consistency: after a torn WAL tail the recovered store equals the
//! state after some prefix of the committed batches, never a mix, and the
//! store keeps working afterwards. Also: orphan segment files from a crash
//! between segment write and manifest update are cleaned up.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mmdb_kernel::{Durability, Store, StoreOptions, WriteBatch};

fn tmp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mmdb-crash-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

type State = BTreeMap<Vec<u8>, Vec<u8>>;

fn snapshot_state(store: &Store) -> State {
    store.scan(b"", &[0xFF; 8], u64::MAX).unwrap().collect_all().unwrap().into_iter().map(|e| (e.key, e.value.to_vec())).collect()
}

#[test]
fn torn_wal_recovers_to_a_prefix() {
    for seed in 1..=12u64 {
        let dir = tmp(&format!("torn{seed}"));
        let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15));
        let opts = StoreOptions { memtable_bytes: 1 << 20, ..Default::default() };
        let store = Store::open(&dir, opts.clone()).unwrap();
        let mut expected: Vec<State> = vec![State::new()];
        let mut cur = State::new();
        for i in 0..200u64 {
            let mut wb = WriteBatch::new();
            for _ in 0..(1 + rng.next() % 4) {
                let k = format!("k{:03}", rng.next() % 50).into_bytes();
                if rng.next().is_multiple_of(5) {
                    wb.delete(k.clone());
                    cur.remove(&k);
                } else {
                    let v = format!("v{i}-{}", rng.next() % 1000).into_bytes();
                    wb.put(k.clone(), v.clone());
                    cur.insert(k, v);
                }
            }
            store.write(&wb, i + 1, Durability::OsBuffer).unwrap();
            expected.push(cur.clone());
        }
        store.close().unwrap();
        // tear the WAL at a random point
        let wal_dir = dir.join("wal");
        let wal = std::fs::read_dir(&wal_dir).unwrap().map(|e| e.unwrap().path()).max().unwrap();
        let len = std::fs::metadata(&wal).unwrap().len();
        let cut = rng.next() % (len + 1);
        std::fs::OpenOptions::new().write(true).open(&wal).unwrap().set_len(cut).unwrap();
        // garbage after the cut, sometimes
        if rng.next().is_multiple_of(2) {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&wal).unwrap();
            f.write_all(&[0xAB; 13]).unwrap();
        }
        let store = Store::open(&dir, opts.clone()).unwrap();
        let got = snapshot_state(&store);
        let prefix = expected.iter().position(|s| *s == got);
        assert!(prefix.is_some(), "seed {seed}: recovered state is not a prefix state (cut at {cut}/{len})");
        // keep working and survive another reopen
        let mut wb = WriteBatch::new();
        wb.put(b"after".to_vec(), b"crash".to_vec());
        store.write(&wb, 10_000, Durability::Fsync).unwrap();
        store.close().unwrap();
        let store = Store::open(&dir, opts).unwrap();
        assert_eq!(store.get(b"after", u64::MAX).unwrap().unwrap().value.as_ref(), b"crash");
        assert!(store.verify().unwrap().iter().all(|l| l.contains("ok")));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn orphan_segment_is_removed_and_flushed_data_survives() {
    let dir = tmp("orphan");
    let opts = StoreOptions { memtable_bytes: 2048, l0_compaction_trigger: 100, ..Default::default() };
    let store = Store::open(&dir, opts.clone()).unwrap();
    for i in 0..500u64 {
        let mut wb = WriteBatch::new();
        wb.put(format!("key{i:04}").into_bytes(), vec![b'x'; 64]);
        store.write(&wb, i + 1, Durability::None).unwrap();
    }
    store.flush().unwrap();
    assert!(store.stats().segments_l0 > 0);
    store.close().unwrap();
    // a segment file that never made it into the manifest
    std::fs::write(dir.join("seg").join("99999999.seg"), b"garbage").unwrap();
    let store = Store::open(&dir, opts).unwrap();
    assert!(!dir.join("seg").join("99999999.seg").exists(), "orphan not removed");
    for i in 0..500u64 {
        assert!(store.get(format!("key{i:04}").as_bytes(), u64::MAX).unwrap().is_some(), "key{i} lost");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
