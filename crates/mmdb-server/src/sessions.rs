//! In-memory session tokens for logged-in users.
//!
//! A token is `mms_` followed by 43 base64url characters of randomness.
//! Sessions expire after 24 hours idle and 7 days absolute. Tokens live
//! only in this process: a restart logs everyone out.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

pub const IDLE_TTL: Duration = Duration::from_secs(24 * 3600);
pub const ABSOLUTE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Clone, Debug)]
pub struct Session {
    pub user: String,
    pub roles: Vec<String>,
    created: Instant,
    last: Instant,
    /// Unix seconds of the absolute expiry, for clients.
    pub expires_unix: u64,
}

#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<String, Session>>,
}

/// 32 random bytes: the kernel's generator when available, otherwise a
/// SHA-256 mix of time, pid and a counter (never reused within a process).
pub fn random_bytes() -> [u8; 32] {
    use std::io::Read;
    let mut out = [0u8; 32];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut out).is_ok() {
            return out;
        }
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = Sha256::new();
    h.update(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_le_bytes());
    h.update((&h as *const _ as usize).to_le_bytes());
    h.finalize().into()
}

fn new_token() -> String {
    format!("mms_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes()))
}

impl Sessions {
    pub fn new() -> Sessions {
        Sessions::default()
    }

    pub fn create(&self, user: &str, roles: Vec<String>) -> (String, u64) {
        let token = new_token();
        let now = Instant::now();
        let expires_unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() + ABSOLUTE_TTL.as_secs();
        self.map.lock().insert(token.clone(), Session { user: user.to_string(), roles, created: now, last: now, expires_unix });
        (token, expires_unix)
    }

    /// Resolve a token, refreshing its idle timer. Expired sessions are removed.
    pub fn resolve(&self, token: &str) -> Option<Session> {
        let mut m = self.map.lock();
        let now = Instant::now();
        let s = m.get(token)?;
        let expired = now.duration_since(s.last) > IDLE_TTL || now.duration_since(s.created) > ABSOLUTE_TTL;
        if expired {
            m.remove(token);
            return None;
        }
        let s = m.get_mut(token)?;
        s.last = now;
        Some(s.clone())
    }

    pub fn revoke(&self, token: &str) -> bool {
        self.map.lock().remove(token).is_some()
    }

    /// Log a user out everywhere (after deletion or a role change).
    pub fn revoke_user(&self, user: &str) -> usize {
        let mut m = self.map.lock();
        let before = m.len();
        m.retain(|_, s| s.user != user);
        before - m.len()
    }

    pub fn len(&self) -> usize {
        self.map.lock().len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.lock().is_empty()
    }
}
