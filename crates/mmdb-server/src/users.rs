//! Users stored in the `_system.users` collection with PBKDF2-HMAC-SHA256
//! password hashes. All access goes through the request language so the
//! same documents are visible to admins through `/v1/db`.

use std::sync::Arc;

use hmac::Hmac;
use mmdb_core::{Engine, EngineError};
use mmdb_types::{json, Document, Value};
use serde_json::{json as j, Value as J};
use sha2::Sha256;

pub const USERS_COLLECTION: &str = "_system.users";
pub const ITERATIONS: u32 = 100_000;
pub const BUILTIN_ROLES: &[&str] = &["admin", "writer", "reader"];

#[derive(Clone, Debug, serde::Serialize)]
pub struct UserInfo {
    pub name: String,
    pub roles: Vec<String>,
    #[serde(rename = "createdAt")]
    pub created_at: Option<String>,
}

fn hash_password(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2::<Hmac<Sha256>>(password.as_bytes(), salt, iterations, &mut out).expect("hmac accepts any key length");
    out
}

/// Constant-time equality.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '@')
}

fn exec(engine: &Engine, req: J) -> Result<J, EngineError> {
    let v = json::from_json(&req).map_err(|e| EngineError::bad(e.to_string()))?;
    mmdb_core::request::execute(engine, &v).map(|out| json::to_json(&out))
}

fn user_of(doc: &J) -> Option<UserInfo> {
    Some(UserInfo {
        name: doc.get("_id")?.as_str()?.to_string(),
        roles: doc.get("roles").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default(),
        created_at: doc.get("createdAt").and_then(|c| c.get("$date")).and_then(|d| d.as_str()).map(|s| s.to_string()),
    })
}

pub fn count(engine: &Engine) -> Result<u64, EngineError> {
    if engine.resolve_collection(USERS_COLLECTION).is_err() {
        return Ok(0);
    }
    Ok(exec(engine, j!({"count": USERS_COLLECTION}))?.get("count").and_then(|c| c.as_u64()).unwrap_or(0))
}

pub fn list(engine: &Engine) -> Result<Vec<UserInfo>, EngineError> {
    if engine.resolve_collection(USERS_COLLECTION).is_err() {
        return Ok(Vec::new());
    }
    let out = exec(engine, j!({"find": USERS_COLLECTION, "sort": {"_id": 1}, "project": {"roles": 1, "createdAt": 1}}))?;
    Ok(out.get("docs").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(user_of).collect()).unwrap_or_default())
}

pub fn get(engine: &Engine, name: &str) -> Result<Option<J>, EngineError> {
    if engine.resolve_collection(USERS_COLLECTION).is_err() {
        return Ok(None);
    }
    let out = exec(engine, j!({"findOne": USERS_COLLECTION, "filter": {"_id": name}}))?;
    Ok(out.get("doc").filter(|d| !d.is_null()).cloned())
}

pub fn create(engine: &Engine, name: &str, password: &str, roles: &[String]) -> Result<UserInfo, EngineError> {
    if !valid_name(name) {
        return Err(EngineError::bad("user name must be 1-64 characters of letters, digits, '_', '-', '.', '@'"));
    }
    if password.len() < 4 {
        return Err(EngineError::bad("password must be at least 4 characters"));
    }
    if roles.is_empty() {
        return Err(EngineError::bad("at least one role is required"));
    }
    let salt = crate::sessions::random_bytes();
    let hash = hash_password(password, &salt, ITERATIONS);
    let doc = j!({
        "_id": name,
        "hash": hex::encode(hash),
        "salt": hex::encode(salt),
        "iterations": ITERATIONS,
        "algo": "pbkdf2-sha256",
        "roles": roles,
        "createdAt": {"$date": mmdb_types::time::format_rfc3339(mmdb_types::time::now_nanos())},
    });
    engine.ensure_collection(USERS_COLLECTION)?;
    match exec(engine, j!({"insert": USERS_COLLECTION, "docs": [doc]})) {
        Ok(_) => Ok(UserInfo { name: name.to_string(), roles: roles.to_vec(), created_at: None }),
        Err(EngineError::Duplicate { .. }) => Err(EngineError::bad(format!("user '{name}' already exists"))),
        Err(e) => Err(e),
    }
}

/// Change password and/or roles.
pub fn update(engine: &Engine, name: &str, password: Option<&str>, roles: Option<&[String]>) -> Result<UserInfo, EngineError> {
    let existing = get(engine, name)?.ok_or(EngineError::NotFound)?;
    let mut set = serde_json::Map::new();
    if let Some(pw) = password {
        if pw.len() < 4 {
            return Err(EngineError::bad("password must be at least 4 characters"));
        }
        let salt = crate::sessions::random_bytes();
        let hash = hash_password(pw, &salt, ITERATIONS);
        set.insert("hash".into(), J::String(hex::encode(hash)));
        set.insert("salt".into(), J::String(hex::encode(salt)));
        set.insert("iterations".into(), J::from(ITERATIONS));
    }
    if let Some(r) = roles {
        if r.is_empty() {
            return Err(EngineError::bad("at least one role is required"));
        }
        set.insert("roles".into(), J::Array(r.iter().map(|x| J::String(x.clone())).collect()));
    }
    if set.is_empty() {
        return Err(EngineError::bad("nothing to update: give password and/or roles"));
    }
    exec(engine, j!({"updateOne": USERS_COLLECTION, "filter": {"_id": name}, "patch": {"$set": J::Object(set)}}))?;
    let roles: Vec<String> = roles.map(|r| r.to_vec()).unwrap_or_else(|| user_of(&existing).map(|u| u.roles).unwrap_or_default());
    Ok(UserInfo { name: name.to_string(), roles, created_at: user_of(&existing).and_then(|u| u.created_at) })
}

pub fn delete(engine: &Engine, name: &str) -> Result<(), EngineError> {
    let target = get(engine, name)?.ok_or(EngineError::NotFound)?;
    let is_admin = user_of(&target).map(|u| u.roles.iter().any(|r| r == "admin")).unwrap_or(false);
    if is_admin {
        let admins = list(engine)?.into_iter().filter(|u| u.roles.iter().any(|r| r == "admin")).count();
        if admins <= 1 {
            return Err(EngineError::bad("cannot delete the last admin user"));
        }
    }
    exec(engine, j!({"deleteOne": USERS_COLLECTION, "filter": {"_id": name}}))?;
    Ok(())
}

/// Verify credentials; `None` for unknown user or wrong password. Always
/// does the hash work so timing does not reveal whether the user exists.
pub fn verify(engine: &Engine, name: &str, password: &str) -> Result<Option<UserInfo>, EngineError> {
    let doc = get(engine, name)?;
    let (salt, stored, iterations) = match &doc {
        Some(d) => (
            hex::decode(d.get("salt").and_then(|s| s.as_str()).unwrap_or("")).unwrap_or_default(),
            hex::decode(d.get("hash").and_then(|s| s.as_str()).unwrap_or("")).unwrap_or_default(),
            d.get("iterations").and_then(|i| i.as_u64()).unwrap_or(ITERATIONS as u64) as u32,
        ),
        None => (vec![0u8; 32], vec![0u8; 32], ITERATIONS),
    };
    let computed = hash_password(password, &salt, iterations.clamp(1_000, 1_000_000));
    if doc.is_some() && ct_eq(&computed, &stored) {
        Ok(doc.as_ref().and_then(user_of))
    } else {
        Ok(None)
    }
}

/// Rules for a set of role names: auth-file roles when configured, with the
/// built-in `admin`, `writer`, `reader` added when not defined there.
pub fn principal_for(cfg: Option<&Arc<crate::auth::AuthConfig>>, user: &str, roles: &[String]) -> crate::auth::Principal {
    use crate::auth::{Rule, StarOrList};
    let mut rules = Vec::new();
    for r in roles {
        if let Some(rs) = cfg.and_then(|c| c.roles.get(r)) {
            rules.extend(rs.iter().cloned());
            continue;
        }
        match r.as_str() {
            "admin" => rules.push(Rule { collections: StarOrList::Star("*".into()), ops: StarOrList::Star("*".into()), filter: None }),
            "writer" => {
                rules.push(Rule { collections: StarOrList::Star("*".into()), ops: StarOrList::List(vec!["read".into(), "write".into()]), filter: None })
            }
            "reader" => rules.push(Rule { collections: StarOrList::Star("*".into()), ops: StarOrList::List(vec!["read".into()]), filter: None }),
            _ => {}
        }
    }
    crate::auth::Principal { roles: roles.to_vec(), rules, user: Some(user.to_string()) }
}

#[allow(dead_code)]
fn _doc(_: Document, _: Value) {}
