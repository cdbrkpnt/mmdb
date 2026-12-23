---
title: Security model
section: concepts
order: 9
summary: What protects a server: credentials, roles, document policies, sandboxing and what is left to the deployment.
---

## Identity

Three ways to present credentials to the HTTP API:

- A shared bearer token (`serve --token`).
- Tokens mapped to roles in an auth file (`serve --auth-file`).
- User accounts with passwords and login sessions (v0.2): `POST /v1/auth/login` returns a session token used as a bearer token; accounts live in `_system.users` with PBKDF2-SHA256 hashes.

The MongoDB listener authenticates with SCRAM-SHA-256 against `--mongo-users`.

## Authorization

Roles grant request operations on collections. Rules can carry a document filter, which turns a role into a row-level policy: the filter is merged into every read and write the role performs. Administrative operations (create or drop collections and indexes, live pipelines, sync push, maintenance, verify, functions, triggers, user management, the `_system` database) require the `admin` role or an explicit grant. Details in [Authentication and RBAC](@/operations/auth-and-rbac.html).

## Isolation of user code

WebAssembly functions run in a fresh interpreter instance per call with a fuel budget and a memory cap and no imports: they cannot touch the file system, the network or other documents except through their JSON input and output.

## Storage integrity

Checksums cover the write-ahead log, every segment block and section, the manifest and blobs. `verify` and `scrub` detect corruption; a corrupted block fails the read instead of returning wrong data.

## What the deployment must provide

- **TLS.** mmdb speaks plain HTTP; terminate TLS in a reverse proxy or a service mesh.
- **Encryption at rest.** Not implemented; use an encrypted volume.
- **Network exposure.** Bind to localhost or a private interface unless authentication is configured. The console is static and safe to expose, but it is only useful with credentials.
- **Secrets.** Keep auth files and tokens out of version control; rotate tokens by editing the auth file and restarting.
