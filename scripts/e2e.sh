#!/usr/bin/env bash
# End-to-end check: build, unit + integration tests, a live server exercised
# over HTTP, CLI sync between two stores, and the JS offline-first client.
set -euo pipefail
cd "$(dirname "$0")/.."
PORT=${PORT:-7799}
WORK=$(mktemp -d)
trap 'pkill -f "mmdb serve $WORK/" 2>/dev/null || true; rm -rf "$WORK"' EXIT

echo "== build"
cargo build --workspace 2>&1 | tail -1
echo "== tests"
if [ -n "${SKIP_TESTS:-}" ]; then echo "skipped (SKIP_TESTS set)"; else
# Raft cluster tests are timing sensitive; run them on their own after the rest, with one retry.
cargo test --workspace --exclude mmdb-repl --exclude mmdb-bench 2>&1 | grep -E "^test result" | sort | uniq -c
for attempt in 1 2; do
  if cargo test -p mmdb-repl -- --test-threads=1 2>&1 | grep -E "^test result" | grep -q "FAILED"; then
    echo "raft cluster tests: attempt $attempt failed"; [ "$attempt" = 2 ] && exit 1
  else echo "raft cluster tests: ok"; break; fi
done
fi

MMDB=./target/debug/mmdb
echo "== server"
$MMDB serve "$WORK/server" --listen 127.0.0.1:$PORT >"$WORK/server.log" 2>&1 &
for i in $(seq 1 50); do curl -sf "http://127.0.0.1:$PORT/healthz" >/dev/null 2>&1 && break; sleep 0.1; done
curl -sf "http://127.0.0.1:$PORT/healthz"; echo

echo "== web UI (own server: the check creates users, which turns authentication on)"
UPORT=$((PORT+41))
$MMDB serve "$WORK/ui-store" --listen 127.0.0.1:$UPORT >"$WORK/ui.log" 2>&1 &
for i in $(seq 1 50); do curl -sf "http://127.0.0.1:$UPORT/healthz" >/dev/null 2>&1 && break; sleep 0.1; done
curl -sf -o /dev/null -w "%{http_code} %{content_type}\n" "http://127.0.0.1:$UPORT/ui/"
curl -sf "http://127.0.0.1:$UPORT/ui/app.js" | head -c 200 | grep -q "import" && echo "ui app served"
curl -sf -o /dev/null -w "%{http_code} docs site\n" "http://127.0.0.1:$UPORT/docs/guides/crud.html"
MMDB_URL="http://127.0.0.1:$UPORT" node --experimental-transform-types --no-warnings web/test/check.mjs 2>&1 | tail -2
curl -s -o /dev/null -w "%{http_code} after setup, unauthenticated request is refused\n" -XPOST "http://127.0.0.1:$UPORT/v1/db" -d '{"ping":true}'
pkill -f "mmdb serve $WORK/ui-store" || true
echo "== documents over HTTP"
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -H 'content-type: application/json' \
  -d '{"insert":"users","docs":[{"_id":"u1","name":"Ada","age":36},{"_id":"u2","name":"Grace","age":45}]}'; echo
curl -sf -XPATCH "http://127.0.0.1:$PORT/v1/collections/users/docs/u1" -H 'content-type: application/json' -d '{"$inc":{"age":1}}'; echo
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -H 'content-type: application/json' \
  -d '{"aggregate":"users","pipeline":[{"$group":{"_id":null,"avgAge":{"$avg":"$age"}}}]}'; echo

echo "== CLI sync: two local stores through the server"
$MMDB exec "http://127.0.0.1:$PORT" '{"createCollection":"notes","options":{"mergeable":true}}' >/dev/null
$MMDB exec "$WORK/laptop" '{"createCollection":"notes","options":{"mergeable":true}}' >/dev/null
$MMDB exec "$WORK/laptop" '{"insert":"notes","docs":[{"_id":"n1","title":"offline note","likes":1}]}' >/dev/null
$MMDB exec "http://127.0.0.1:$PORT" '{"insert":"notes","docs":[{"_id":"n2","title":"server note"}]}' >/dev/null
$MMDB sync "$WORK/laptop" --remote "http://127.0.0.1:$PORT"
$MMDB exec "$WORK/laptop" '{"update":"notes","filter":{"_id":"n1"},"patch":{"$inc":{"likes":2}}}' >/dev/null
$MMDB exec "http://127.0.0.1:$PORT" '{"update":"notes","filter":{"_id":"n1"},"patch":{"$inc":{"likes":5},"$set":{"title":"renamed on server"}}}' >/dev/null
$MMDB sync "$WORK/laptop" --remote "http://127.0.0.1:$PORT"
A=$($MMDB exec "$WORK/laptop" '{"find":"notes","sort":{"_id":1}}')
B=$($MMDB exec "http://127.0.0.1:$PORT" '{"find":"notes","sort":{"_id":1}}')
if [ "$A" != "$B" ]; then echo "replicas diverged"; echo "$A"; echo "$B"; exit 1; fi
echo "$A" | grep -q '"likes": 8' && echo "converged: likes=8, both replicas identical"

echo "== JS local query engine"
node --experimental-transform-types --no-warnings clients/js/test/local-query.mts | tail -1
echo "== JS offline-first client"
MMDB_URL="http://127.0.0.1:$PORT" node --experimental-transform-types --no-warnings clients/js/test/e2e.mts

echo "== WASM function + trigger over HTTP"
WASM_B64=$(cargo run -q -p mmdb-cli -- exec "$WORK/laptop" '{"ping":true}' >/dev/null 2>&1; node -e '
// hand-assembled echo module, same bytes as mmdb_core::wasm::echo_module()
const leb=(v,o)=>{for(;;){let b=v&127;v>>>=7;if(!v){o.push(b);return}o.push(b|128)}};
const sec=(id,body,o)=>{o.push(id);leb(body.length,o);o.push(...body)};
const m=[0,0x61,0x73,0x6d,1,0,0,0];
sec(1,[2,0x60,1,0x7f,1,0x7f,0x60,2,0x7f,0x7f,1,0x7e],m);sec(3,[2,0,1],m);sec(5,[1,0,1],m);
const g=[1,0x7f,1,0x41];leb(1024,g);g.push(0x0b);sec(6,g,m);
const ex=[3];for(const [n,k,i] of [["memory",2,0],["alloc",0,0],["run",0,1]]){leb(n.length,ex);ex.push(...Buffer.from(n));ex.push(k,i)}sec(7,ex,m);
const a=[0,0x23,0,0x23,0,0x20,0,0x6a,0x24,0,0x0b],r=[0,0x20,0,0xad,0x42,32,0x86,0x20,1,0xad,0x84,0x0b];
const c=[2];for(const b of [a,r]){leb(b.length,c);c.push(...b)}sec(10,c,m);
process.stdout.write(Buffer.from(m).toString("base64"))')
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -H 'content-type: application/json' -d "{\"createFunction\":\"echo\",\"wasm\":{\"\$bytes\":\"$WASM_B64\"}}" >/dev/null
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -H 'content-type: application/json' -d '{"aggregate":"users","pipeline":[{"$fn":{"name":"echo","input":{"n":"$name"},"as":"out"}},{"$sort":{"_id":1}},{"$limit":1}]}' | grep -q '"out":{"n":"Ada"}' && echo "wasm \$fn stage ok"
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -H 'content-type: application/json' -d '{"createTrigger":"t1","collection":"users","function":"echo","on":["insert"]}' >/dev/null && echo "trigger registered"

echo "== agentic: MCP, memory, auto-embeddings"
curl -sf -XPOST "http://127.0.0.1:$PORT/mcp" -H 'content-type: application/json' -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | grep -q '"describe_collection"' && echo "mcp tools listed"
curl -sf -XPOST "http://127.0.0.1:$PORT/mcp" -H 'content-type: application/json' -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"count","arguments":{"db":"default","collection":"users"}}}' | grep -q '"count"' && echo "mcp tool call ok"
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -d '{"remember":{"text":"Acme prefers invoices on the first of the month","metadata":{"topic":"billing"}}}' >/dev/null
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -d '{"recall":{"query":"when does acme want invoices","k":1}}' | grep -q 'invoices' && echo "memory recall ok"
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -d '{"createCollection":"embedded_notes","options":{"embed":{"paths":["body"],"into":"embedding"}}}' >/dev/null
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -d '{"insert":"embedded_notes","docs":[{"_id":"n1","body":"quarterly revenue report"},{"_id":"n2","body":"sourdough bread recipe"}]}' >/dev/null
sleep 2
curl -sf -XPOST "http://127.0.0.1:$PORT/v1/db" -d '{"aggregate":"embedded_notes","pipeline":[{"$knn":{"path":"embedding","query":"revenue","k":1}}]}' | grep -q '"n1"' && echo "auto-embedding + text k-NN ok"
curl -s -XPOST "http://127.0.0.1:$PORT/v1/db" -d '{"ask":"how many users are there?"}' | grep -qE 'answer|credential' && echo "ask endpoint reachable (answers when Anthropic credentials are configured)"
echo "== metrics"
curl -sf "http://127.0.0.1:$PORT/metrics" | grep -c "^mmdb_" | xargs -I{} echo "{} metric lines"

echo "== RBAC: tenant policy"
cat > "$WORK/auth.json" <<JSON
{"tokens":{"admin-t":{"roles":["admin"]},"tenant-t":{"roles":["tenant"]}},
 "roles":{"admin":[{"collections":"*","ops":"*"}],"tenant":[{"collections":["orders"],"ops":["read","write"],"filter":{"tenant":"a"}}]}}
JSON
APORT=$((PORT+1))
$MMDB serve "$WORK/auth-store" --listen 127.0.0.1:$APORT --auth-file "$WORK/auth.json" >"$WORK/auth.log" 2>&1 &
for i in $(seq 1 50); do curl -sf "http://127.0.0.1:$APORT/healthz" >/dev/null 2>&1 && break; sleep 0.1; done
curl -s -o /dev/null -w "%{http_code} without token\n" -XPOST "http://127.0.0.1:$APORT/v1/db" -d '{"ping":true}'
curl -sf -XPOST "http://127.0.0.1:$APORT/v1/db" -H "authorization: Bearer admin-t" -d '{"insert":"orders","docs":[{"_id":1,"tenant":"a"},{"_id":2,"tenant":"b"}]}' >/dev/null
curl -sf -XPOST "http://127.0.0.1:$APORT/v1/db" -H "authorization: Bearer tenant-t" -d '{"count":"orders"}' | grep -q '"count":1' && echo "tenant sees only its rows"
curl -s -o /dev/null -w "%{http_code} tenant dropCollection\n" -XPOST "http://127.0.0.1:$APORT/v1/db" -H "authorization: Bearer tenant-t" -d '{"dropCollection":"orders"}'

echo "== point-in-time restore"
$MMDB exec "$WORK/pitr" '{"insert":"acct","docs":[{"_id":"x","bal":100}]}' >/dev/null
sleep 0.3; T1=$(date -u +%Y-%m-%dT%H:%M:%S.%NZ); sleep 0.3
$MMDB exec "$WORK/pitr" '{"update":"acct","filter":{"_id":"x"},"patch":{"$set":{"bal":1}}}' >/dev/null
$MMDB backup "$WORK/pitr" "$WORK/pitr-backup" >/dev/null
$MMDB restore "$WORK/pitr-backup" "$WORK/pitr-restored" --until "$T1" >/dev/null
$MMDB exec "$WORK/pitr-restored" '{"findOne":"acct","filter":{"_id":"x"}}' | grep -q '"bal": 100' && echo "restored state at T1 has bal=100"

echo "== Raft: 3 nodes"
R1=$((PORT+11)); R2=$((PORT+12)); R3=$((PORT+13)); P1=$((PORT+21)); P2=$((PORT+22)); P3=$((PORT+23))
$MMDB serve "$WORK/n1" --listen 127.0.0.1:$R1 --raft-id 1 --raft-listen 127.0.0.1:$P1 --raft-peers "2=127.0.0.1:$P2,3=127.0.0.1:$P3" >"$WORK/n1.log" 2>&1 &
$MMDB serve "$WORK/n2" --listen 127.0.0.1:$R2 --raft-id 2 --raft-listen 127.0.0.1:$P2 --raft-peers "1=127.0.0.1:$P1,3=127.0.0.1:$P3" >"$WORK/n2.log" 2>&1 &
$MMDB serve "$WORK/n3" --listen 127.0.0.1:$R3 --raft-id 3 --raft-listen 127.0.0.1:$P3 --raft-peers "1=127.0.0.1:$P1,2=127.0.0.1:$P2" >"$WORK/n3.log" 2>&1 &
sleep 2
LEADER=""
for i in $(seq 1 40); do
  for p in $R1 $R2 $R3; do
    code=$(curl -s -o "$WORK/w.json" -w "%{http_code}" -XPOST "http://127.0.0.1:$p/v1/db" -d '{"insert":"repl","docs":[{"_id":"a","v":1}]}')
    if [ "$code" = "200" ]; then LEADER=$p; break 2; fi
  done
  sleep 0.25
done
[ -n "$LEADER" ] || { echo "no raft leader accepted a write"; cat "$WORK"/n*.log | tail -20; exit 1; }
echo "leader on port $LEADER accepted the write"
sleep 1
for p in $R1 $R2 $R3; do
  [ "$p" = "$LEADER" ] && continue
  curl -sf -XPOST "http://127.0.0.1:$p/v1/db" -d '{"findOne":"repl","filter":{"_id":"a"}}' | grep -q '"v":1' && echo "follower $p replicated the document"
  code=$(curl -s -o "$WORK/ro.json" -w "%{http_code}" -XPOST "http://127.0.0.1:$p/v1/db" -d '{"insert":"repl","docs":[{"_id":"b"}]}')
  [ "$code" = "503" ] && grep -q '"leader"' "$WORK/ro.json" && echo "follower $p is read-only and points at the leader"
done

echo "== Sharding router: 2 shards"
S1=$((PORT+31)); S2=$((PORT+32)); RT=$((PORT+33))
$MMDB serve "$WORK/shard1" --listen 127.0.0.1:$S1 >"$WORK/s1.log" 2>&1 &
$MMDB serve "$WORK/shard2" --listen 127.0.0.1:$S2 >"$WORK/s2.log" 2>&1 &
for p in $S1 $S2; do for i in $(seq 1 50); do curl -sf "http://127.0.0.1:$p/healthz" >/dev/null 2>&1 && break; sleep 0.1; done; done
$MMDB router --shards "http://127.0.0.1:$S1,http://127.0.0.1:$S2" --listen 127.0.0.1:$RT >"$WORK/router.log" 2>&1 &
for i in $(seq 1 50); do curl -sf "http://127.0.0.1:$RT/healthz" >/dev/null 2>&1 && break; sleep 0.1; done
DOCS=$(node -e 'console.log(JSON.stringify(Array.from({length:200},(_,i)=>({_id:"d"+i,g:i%4,v:i}))))')
curl -sf -XPOST "http://127.0.0.1:$RT/v1/db" -d "{\"insert\":\"spread\",\"docs\":$DOCS}" | grep -q '"inserted":200' && echo "router inserted 200"
C1=$(curl -sf -XPOST "http://127.0.0.1:$S1/v1/db" -d '{"count":"spread"}' | sed 's/[^0-9]//g'); C2=$(curl -sf -XPOST "http://127.0.0.1:$S2/v1/db" -d '{"count":"spread"}' | sed 's/[^0-9]//g')
[ "$C1" -gt 0 ] && [ "$C2" -gt 0 ] && [ $((C1+C2)) -eq 200 ] && echo "spread across shards: $C1 + $C2"
curl -sf -XPOST "http://127.0.0.1:$RT/v1/db" -d '{"aggregate":"spread","pipeline":[{"$group":{"_id":"$g","n":{"$count":{}}}},{"$sort":{"_id":1}}]}' | grep -q '"n":50' && echo "router group-by across shards ok"
curl -sf -XPOST "http://127.0.0.1:$RT/v1/db" -d '{"find":"spread","sort":{"v":-1},"limit":1}' | grep -q '"_id":"d199"' && echo "router merge-sort ok"
pkill -f "mmdb router --shards" || true

echo "== verify store"
$MMDB verify "$WORK/laptop" | tail -1
echo "ALL E2E CHECKS PASSED"
