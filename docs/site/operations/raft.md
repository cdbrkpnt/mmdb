---
title: Replication with Raft
section: operations
order: 5
summary: Three or five servers replicate every commit; followers serve reads and point writers at the leader.
---

## Start a group

```sh
# node 1
mmdb serve ./n1 --listen 10.0.0.1:7777 --raft-id 1 --raft-listen 10.0.0.1:7791 --raft-peers 2=10.0.0.2:7791,3=10.0.0.3:7791
# node 2
mmdb serve ./n2 --listen 10.0.0.2:7777 --raft-id 2 --raft-listen 10.0.0.2:7791 --raft-peers 1=10.0.0.1:7791,3=10.0.0.3:7791
# node 3
mmdb serve ./n3 --listen 10.0.0.3:7777 --raft-id 3 --raft-listen 10.0.0.3:7791 --raft-peers 1=10.0.0.1:7791,2=10.0.0.2:7791
```

Within a second a leader is elected. Writes go to the leader; a write on a follower answers:

```text
HTTP/1.1 503 Service Unavailable
X-Mmdb-Leader: 1@10.0.0.1:7791
{"error": {"code": "read_only", "message": "store is read-only (replica or follower)", "status": 503, "leader": "1@10.0.0.1:7791"}}
```

Clients retry against the leader. `GET /v1/cluster/status` reports `{mode: "raft", readOnly, leader: {id, addr}, raft: {node, role, term, commitIndex, appliedIndex, matchIndex, lastIndex, firstIndex, snapshotIndex, logBytes, peers: [{id, addr}], ...}}` (`mode: "standalone"` on a single server); the console's **Replication** view renders it with per-peer lag and the leader.

## How it works

- The leader runs each commit through a hook that appends the batch to its Raft log (`<store>/raft/log.bin`, fsynced) and waits for a majority before the local write.
- Followers apply committed batches with the leader's timestamps, so time travel and the change log are identical across the group; they reload the catalog when it changes.
- Elections use randomised 150 to 300 ms timeouts, 50 ms heartbeats and a pre-vote round, so a restarted or partitioned node cannot depose a healthy leader.
- Log compaction keeps a tail (`keep_tail`, 1000 entries) beyond what every live peer has applied.
- A peer that needs compacted entries receives a state snapshot streamed in 4 MB chunks and continues from there; it keeps the current state but loses history older than the snapshot.
- The applied index is persisted so a restarted node resumes rather than replaying.

## Reads

Followers serve reads from their own copy and may lag by the replication delay. Read from the leader when you need read-your-writes.

## Limitations

Static membership (no runtime add or remove of peers), no leader leases, full-scan snapshots. Mergeable-collection sync is independent of Raft and works between any two stores or groups.

## Checklist

- Odd group sizes (3 or 5).
- Separate disks per node; the log is fsynced on every append.
- Expose the Raft port only inside the cluster network.
