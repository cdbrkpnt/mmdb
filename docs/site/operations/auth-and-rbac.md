---
title: Authentication and access control
section: operations
order: 2
summary: Tokens, role-based rules, document-level policies, and (v0.2) user accounts with login sessions.
---

## Shared token

`mmdb serve ./data --token secret` requires `Authorization: Bearer secret` on every API route except `/healthz`, the console files and the docs.

## Roles and policies

`--auth-file auth.json`:

```json
{
  "tokens": { "<token>": { "roles": ["admin"] }, "<token2>": { "roles": ["tenant-a"] } },
  "roles": {
    "admin":    [ { "collections": "*", "ops": "*" } ],
    "reader":   [ { "collections": ["users", "orders"], "ops": ["read"] } ],
    "operator": [ { "collections": "*", "ops": ["maintenance", "verify", "read"] } ],
    "tenant-a": [ { "collections": ["orders"], "ops": ["read", "write"], "filter": { "tenant": "a" } } ]
  }
}
```

- `ops` names request operations, the aliases `read` (find, findOne, count, aggregate, get, scan, shapes, history, diff, changes, live, explain, listIndexes, listCollections, stats, ping) and `write` (insert, update, updateOne, replace, delete, deleteOne, put, del), or `*`.
- Administrative operations need `admin` or an explicit grant: createCollection, dropCollection, createIndex, dropIndex, live create and drop, sync push, maintenance, verify, functions, triggers.
- A rule with `filter` is a document policy. It is merged with `$and` into the filters of find, findOne, count, update and delete and into the leading `$match` of aggregate. Under a policy, insert, replace, key-value operations, change streams and `$lookup` from the collection are denied, because they could leak or write rows outside the slice.
- Pipelines are checked for `$lookup.from`, `$graphLookup.from`, `$out` and `$merge.into`. Transactions are checked item by item.
- Denials answer `403 forbidden`.

## User accounts and login (v0.2)

Accounts live in `_system.users` with PBKDF2-HMAC-SHA256 hashes (100,000 iterations, per-user salt). Sessions are bearer tokens prefixed `mms_` with a 24-hour idle and 7-day absolute expiry.

| Route | Purpose |
|-------|---------|
| `GET /v1/auth/status` | `{setupRequired, authRequired, user}`; public |
| `POST /v1/auth/setup {user, password}` | creates the first admin while no users exist |
| `POST /v1/auth/login {user, password}` | `{token, user: {name, roles}, expires}` |
| `POST /v1/auth/logout`, `GET /v1/auth/me` | session management |
| `GET/POST /v1/auth/users`, `PUT/DELETE /v1/auth/users/{name}` | user management (admin); a user may change their own password; the last admin cannot be deleted |

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/auth/setup -d '{"user": "root", "password": "correct horse battery staple"}'
TOKEN=$(curl -s -XPOST localhost:7777/v1/auth/login -d '{"user": "root", "password": "correct horse battery staple"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
curl -s -H "Authorization: Bearer $TOKEN" -XPOST localhost:7777/v1/auth/users -d '{"user": "analyst", "password": "...", "roles": ["reader"]}'
```
```cli
mmdb exec http://127.0.0.1:7777 '{"count": "users"}' --token "$TOKEN"
```
```js
const db = new Mmdb({ url });
const { token, user } = await db.auth.login("root", "correct horse battery staple");
db.setToken(token);
await db.auth.users.create({ user: "analyst", password: "...", roles: ["reader"] });
```
:::

Built-in roles when no auth file is configured: `admin` (everything), `writer` (read and write on all collections), `reader` (read on all collections). With an auth file, its roles are used and the built-ins are added if missing. Only `admin` may touch the `_system` database.

`authRequired` becomes true as soon as a token, an auth file or at least one user exists. Until then the API is open and the console prompts to create the first administrator.

## MongoDB listener

`--mongo-users name:password,...` enables SCRAM-SHA-256 for the wire listener; see [MongoDB compatibility](mongo.html).
