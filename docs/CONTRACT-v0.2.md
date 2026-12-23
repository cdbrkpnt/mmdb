# v0.2 contract: databases, authentication, console

Shared by the agents implementing these in parallel. Code to this; report gaps.

## Databases (engine + request language) — owner: core agent

- A collection's full name is `<database>.<collection>`. A name without a dot belongs to database `default`.
  `CollectionMeta.name` keeps the full name; add `CollectionMeta::database()` and `::short_name()` helpers.
- Reserved database `_system` holds internal collections (`_system.users`, live-pipeline persist collections `_system.live_<name>`, the UI probe). `listDatabases` hides `_system` unless `"includeSystem": true`.
- Every request document may carry `"db": "<database>"`. Unqualified collection names anywhere in that request (the op's collection, `$lookup.from`, `$graphLookup.from`, `$out`, `$merge.into`, `$traverse` ref targets by convention, `createIndex`, `history`, `shapes`, `changes.collection`, `transaction` items, `live` inner requests, `sync.collections`) are qualified with it. Qualified names (containing a dot) are left alone. Without `db`, unqualified names mean `default`.
- New ops: `{"listDatabases": true}` → `{databases: [{name, collections: n, documents: n}]}`;
  `{"createDatabase": name}` → creates an empty marker so an empty database is listed (store a catalog meta key `db:<name>`); `{"dropDatabase": name}` → drops every collection in it (and the marker) → `{dropped: n}`;
  `{"listCollections": true, "db": name}` → only that database's collections, each with `database` and `collection` (short) fields plus the full `name`.
  `{"useDatabase": ...}` does not exist: the client sends `db` per request.
- Validation: database and collection names: `[A-Za-z0-9_-]{1,64}`; a name may contain exactly one dot when fully qualified.
- `Engine` API: `list_databases(include_system) -> Vec<DatabaseInfo{name, collections, documents}>`, `create_database(name)`, `drop_database(name) -> usize`, `qualify(db: Option<&str>, name: &str) -> String`.
- Change-stream entries, live pipelines and sync ops use full collection names.
- Mongo wire (mmdb-mongo): the command's `$db` becomes the request `db` (so `use shop; db.orders.find()` maps to `shop.orders`); `listDatabases` and `dropDatabase` map to the new ops. Owner: core agent also updates mmdb-mongo for this mapping (small change in commands.rs: add `db` to each request document).
- Router: unchanged (request documents pass through with `db`).

## Authentication (server) — owner: server agent

Users live in `_system.users` as documents `{_id: <name>, hash: <hex>, salt: <hex>, iterations: 100000, algo: "pbkdf2-sha256", roles: [..], createdAt}`; the server reads and writes them through `mmdb_core::request::execute` with full names (no engine changes needed). Add `sha2`, `hmac`, `pbkdf2` deps (already used by mmdb-mongo, cached) and `rand`-free randomness from `getrandom`? No: generate tokens/salts from `std::fs::read("/dev/urandom")` 32 bytes with a fallback to a SHA-256 time/counter mixer.

Routes (JSON; errors in the usual `{error:{code,message,status}}` shape):
- `GET  /v1/auth/status` → `{setupRequired: bool, authRequired: bool, user: {name, roles} | null, version}` (public)
- `POST /v1/auth/setup {user, password}` → creates the first user with roles `["admin"]`; allowed only while no users exist; returns `{token, user, expires}` (public)
- `POST /v1/auth/login {user, password}` → `{token, user: {name, roles}, expires}`; wrong credentials → 401 `invalid_credentials` with a constant-time compare (public)
- `POST /v1/auth/logout` → `{ok: true}` (bearer)
- `GET  /v1/auth/me` → `{user: {name, roles}}` (bearer)
- `GET  /v1/auth/users` → `{users: [{name, roles, createdAt}]}` (admin); `POST /v1/auth/users {user, password, roles}` (admin); `PUT /v1/auth/users/{name} {password?, roles?}` (admin, or the user themself for password only); `DELETE /v1/auth/users/{name}` (admin; refuse deleting the last admin)
- Session tokens: `mms_` + 43 base64url chars, kept in an in-memory map with 24 h idle expiry and 7 d absolute expiry; a `Principal` with the user's roles is attached exactly like the auth-file token principals so the existing RBAC decisions apply.
- Roles when no auth file is configured: built-in `admin` (everything), `writer` (`read` + `write` on all collections), `reader` (`read` on all collections). When an auth file exists, its roles are used and the built-ins are added if not defined.
- `authRequired` is true when an auth file has tokens, `--token` is set, or at least one user exists. When false, requests without a token run as an anonymous admin (development mode) and the UI shows the setup screen.
- Static UI routes and the three public auth routes never require auth. RBAC must also protect the `_system` database: only `admin` may read or write `_system.*` through `/v1/db`.
- `ServerOptions` gains nothing new; sessions live in `AppState`.

## Console (web/) — owner: UI agent

- Login and first-run setup screens driven by `GET /v1/auth/status`; token stored in `localStorage` (`mmdb-ui-session`); 401 anywhere returns to login; user menu with name, roles, change password, logout; Users view (admin) with create/edit roles/reset password/delete.
- Database selector in the top bar: lists `listDatabases`, create and drop database, remembers the choice; every request carries `db`; the Collections view shows only the current database; `_system` reachable for admins through a toggle.
- Theme system: mode (system, light, dark), accent palette (at least six named palettes), density (comfortable, compact), font size; persisted; applied through CSS custom properties on `<html data-theme data-accent data-density>`; every component styled through tokens; prefers-reduced-motion honoured.
- Dashboard home: database and collection counts, document totals, engine stats cards, recent changes, quick actions.
- JSON editors with hand-rolled syntax highlighting (a `<pre>` overlay behind a transparent `<textarea>`), bracket matching errors shown inline, format button.
- Tables: sticky header, column resize not required, row hover, density aware, horizontal scroll, empty and loading states.
- Command palette (Ctrl+K) to jump to views, collections and actions; keyboard shortcuts listed in a help dialog (`?`).
- Responsive: collapsible sidebar under 900 px.
- JS client (`clients/js/src/index.ts`): `Mmdb` gains `db` option (sent as `db` on every request document unless the request already has one), `auth.status()/setup()/login()/logout()/me()/users()...`, `setToken()`; `OfflineStore.sync` keeps working with full names. Rebuild `web/vendor` with `scripts/build-web.sh`.
