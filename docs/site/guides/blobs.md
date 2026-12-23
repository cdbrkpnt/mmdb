---
title: Blobs and files
section: guides
order: 12
summary: Store large binary objects once, by content hash, and reference them from documents.
---

Blobs are stored outside documents in a content-addressed store (BLAKE3). Identical content is stored once. Documents reference a blob with `{"$blob": {"hash", "len"}}`; the engine counts references and maintenance removes blobs no document points at.

:::tabs
```curl
BLOB=$(curl -s -XPOST localhost:7777/v1/blobs --data-binary @photo.jpg)
echo "$BLOB"
curl -s -XPOST localhost:7777/v1/db -d "{\"insert\": \"files\", \"docs\": [{\"_id\": \"photo-1\", \"name\": \"photo.jpg\", \"data\": $BLOB}]}"
HASH=$(echo "$BLOB" | python3 -c 'import sys,json;print(json.load(sys.stdin)["$blob"]["hash"])')
curl -s -o copy.jpg localhost:7777/v1/blobs/$HASH
```
```cli
# blobs are uploaded over HTTP; the CLI references them in documents like any value
mmdb exec http://127.0.0.1:7777 '{"find": "files", "project": {"name": 1, "data": 1}}'
```
```js
const ref = await db.blobs.put(fileInput.files[0]);                 // {$blob: {hash, len}}
await db.collection("files").insert({ name: "photo.jpg", data: ref });
const blob = await db.blobs.get(ref.$blob.hash);                      // a Blob you can display or download
```
:::

- Uploads stream to a temporary file and are renamed into place, so a crash never leaves a partial blob under a valid name.
- `GET /v1/blobs/{hash}` streams with `Content-Length`.
- `verify` checks every blob against its hash.
- Blobs are not replicated by Raft (only the kernel key space is) and not synced to offline replicas; keep blob storage shared or re-upload on each node. This is a known limitation.
