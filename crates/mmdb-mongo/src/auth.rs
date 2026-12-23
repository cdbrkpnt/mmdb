//! SCRAM-SHA-256 server side (RFC 5802 / RFC 7677) as MongoDB drivers use it
//! through `saslStart` / `saslContinue`. Passwords are prepared without
//! SASLprep (ASCII passwords behave identically; MongoDB applies SASLprep
//! for SCRAM-SHA-256, so non-ASCII passwords may not match).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

pub const ITERATIONS: u32 = 15_000;
pub const MECHANISM: &str = "SCRAM-SHA-256";

/// Users accepted by the MongoDB listener. Passwords are hashed at startup.
#[derive(Clone, Debug, Default)]
pub struct MongoAuth {
    pub users: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct Credential {
    pub salt: Vec<u8>,
    pub iterations: u32,
    pub stored_key: [u8; 32],
    pub server_key: [u8; 32],
}

pub struct AuthState {
    pub users: HashMap<String, Credential>,
}

static COUNTER: AtomicU64 = AtomicU64::new(1);

/// Random-looking bytes from the time, the counter and a hash: enough for
/// nonces and salts (unpredictable to a remote client, not a CSPRNG).
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n + 32);
    let mut i = 0u64;
    while out.len() < n {
        let mut h = Sha256::new();
        h.update(mmdb_types::time::now_nanos().to_le_bytes());
        h.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        h.update(i.to_le_bytes());
        h.update((&out as *const Vec<u8> as usize).to_le_bytes());
        out.extend_from_slice(&h.finalize());
        i += 1;
    }
    out.truncate(n);
    out
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    m.update(data);
    m.finalize().into_bytes().into()
}

fn h(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn salted_password(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut out);
    out
}

impl Credential {
    pub fn derive(password: &str, salt: Vec<u8>, iterations: u32) -> Credential {
        let sp = salted_password(password, &salt, iterations);
        let client_key = hmac(&sp, b"Client Key");
        Credential { salt, iterations, stored_key: h(&client_key), server_key: hmac(&sp, b"Server Key") }
    }
}

impl AuthState {
    pub fn new(cfg: &MongoAuth) -> AuthState {
        let mut users = HashMap::new();
        for (name, password) in &cfg.users {
            users.insert(name.clone(), Credential::derive(password, random_bytes(16), ITERATIONS));
        }
        AuthState { users }
    }
}

/// One SCRAM conversation on a connection.
pub enum Conversation {
    /// server-first sent; waiting for client-final
    AwaitingClientFinal { user: String, nonce: String, client_first_bare: String, server_first: String, skip_empty_exchange: bool },
    /// server-final sent with done=false; one empty exchange closes it
    Finished { user: String },
}

pub struct SaslReply {
    pub payload: Vec<u8>,
    pub done: bool,
    /// Set once the client is authenticated.
    pub user: Option<String>,
}

#[derive(Debug)]
pub struct SaslError(pub String);

fn parse_attrs(msg: &str) -> HashMap<char, String> {
    msg.split(',')
        .filter_map(|part| {
            let mut it = part.splitn(2, '=');
            let k = it.next()?.chars().next()?;
            Some((k, it.next().unwrap_or("").to_string()))
        })
        .collect()
}

/// Handle `saslStart`: returns the server-first message.
pub fn start(auth: &AuthState, mechanism: &str, payload: &[u8], skip_empty_exchange: bool) -> Result<(Conversation, SaslReply), SaslError> {
    if mechanism != MECHANISM {
        return Err(SaslError(format!("unsupported mechanism {mechanism}; use {MECHANISM}")));
    }
    let text = std::str::from_utf8(payload).map_err(|_| SaslError("client-first message is not UTF-8".into()))?;
    // gs2 header: "n,," or "n,a=authzid," ; "y," / "p=" are not supported
    let bare = match text.strip_prefix("n,") {
        Some(rest) => rest.split_once(',').map(|x| x.1).ok_or_else(|| SaslError("malformed gs2 header".into()))?,
        None => return Err(SaslError("channel binding is not supported".into())),
    };
    let attrs = parse_attrs(bare);
    let user = attrs.get(&'n').cloned().ok_or_else(|| SaslError("client-first lacks n=".into()))?;
    let user = user.replace("=2C", ",").replace("=3D", "=");
    let cnonce = attrs.get(&'r').cloned().ok_or_else(|| SaslError("client-first lacks r=".into()))?;
    let cred = auth.users.get(&user).ok_or_else(|| SaslError("Authentication failed.".into()))?;
    let snonce = base64::engine::general_purpose::STANDARD.encode(random_bytes(18));
    let nonce = format!("{cnonce}{snonce}");
    let server_first = format!("r={nonce},s={},i={}", base64::engine::general_purpose::STANDARD.encode(&cred.salt), cred.iterations);
    let conv = Conversation::AwaitingClientFinal { user, nonce, client_first_bare: bare.to_string(), server_first: server_first.clone(), skip_empty_exchange };
    Ok((conv, SaslReply { payload: server_first.into_bytes(), done: false, user: None }))
}

/// Handle `saslContinue`.
pub fn cont(auth: &AuthState, conv: Conversation, payload: &[u8]) -> Result<(Option<Conversation>, SaslReply), SaslError> {
    match conv {
        Conversation::Finished { user } => Ok((None, SaslReply { payload: Vec::new(), done: true, user: Some(user) })),
        Conversation::AwaitingClientFinal { user, nonce, client_first_bare, server_first, skip_empty_exchange } => {
            let text = std::str::from_utf8(payload).map_err(|_| SaslError("client-final message is not UTF-8".into()))?;
            let attrs = parse_attrs(text);
            if attrs.get(&'r').map(|r| r != &nonce).unwrap_or(true) {
                return Err(SaslError("Authentication failed: nonce mismatch".into()));
            }
            let proof_b64 = attrs.get(&'p').ok_or_else(|| SaslError("client-final lacks p=".into()))?;
            let proof = base64::engine::general_purpose::STANDARD.decode(proof_b64).map_err(|_| SaslError("bad proof encoding".into()))?;
            let without_proof = match text.rfind(",p=") {
                Some(i) => &text[..i],
                None => return Err(SaslError("client-final lacks proof".into())),
            };
            let cred = auth.users.get(&user).ok_or_else(|| SaslError("Authentication failed.".into()))?;
            let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
            let client_signature = hmac(&cred.stored_key, auth_message.as_bytes());
            if proof.len() != 32 {
                return Err(SaslError("Authentication failed: bad proof length".into()));
            }
            let mut client_key = [0u8; 32];
            for i in 0..32 {
                client_key[i] = proof[i] ^ client_signature[i];
            }
            if h(&client_key) != cred.stored_key {
                return Err(SaslError("Authentication failed.".into()));
            }
            let server_signature = hmac(&cred.server_key, auth_message.as_bytes());
            let payload = format!("v={}", base64::engine::general_purpose::STANDARD.encode(server_signature)).into_bytes();
            if skip_empty_exchange {
                Ok((None, SaslReply { payload, done: true, user: Some(user) }))
            } else {
                Ok((Some(Conversation::Finished { user: user.clone() }), SaslReply { payload, done: false, user: Some(user) }))
            }
        }
    }
}

/// Client-side helper used by tests: compute the client-final message for
/// a server-first message. Returns (client_final, expected server signature).
pub fn client_final(password: &str, client_first_bare: &str, server_first: &str) -> (String, Vec<u8>) {
    let attrs = parse_attrs(server_first);
    let nonce = attrs[&'r'].clone();
    let salt = base64::engine::general_purpose::STANDARD.decode(&attrs[&'s']).unwrap();
    let iterations: u32 = attrs[&'i'].parse().unwrap();
    let sp = salted_password(password, &salt, iterations);
    let client_key = hmac(&sp, b"Client Key");
    let stored_key = h(&client_key);
    let without_proof = format!("c=biws,r={nonce}");
    let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
    let client_signature = hmac(&stored_key, auth_message.as_bytes());
    let mut proof = [0u8; 32];
    for i in 0..32 {
        proof[i] = client_key[i] ^ client_signature[i];
    }
    let server_key = hmac(&sp, b"Server Key");
    let server_signature = hmac(&server_key, auth_message.as_bytes());
    (format!("{without_proof},p={}", base64::engine::general_purpose::STANDARD.encode(proof)), server_signature.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_exchange_succeeds_and_wrong_password_fails() {
        let auth = AuthState::new(&MongoAuth { users: vec![("alice".into(), "s3cret".into())] });
        let client_first_bare = "n=alice,r=clientnonce123";
        let (conv, r1) = start(&auth, MECHANISM, format!("n,,{client_first_bare}").as_bytes(), false).unwrap();
        assert!(!r1.done);
        let server_first = String::from_utf8(r1.payload).unwrap();
        let (cf, expected_sig) = client_final("s3cret", client_first_bare, &server_first);
        let (conv2, r2) = cont(&auth, conv, cf.as_bytes()).unwrap();
        assert!(!r2.done);
        assert_eq!(r2.user.as_deref(), Some("alice"));
        assert_eq!(String::from_utf8(r2.payload).unwrap(), format!("v={}", base64::engine::general_purpose::STANDARD.encode(expected_sig)));
        let (_, r3) = cont(&auth, conv2.unwrap(), b"").unwrap();
        assert!(r3.done);
        // wrong password
        let (conv, r1) = start(&auth, MECHANISM, format!("n,,{client_first_bare}").as_bytes(), true).unwrap();
        let server_first = String::from_utf8(r1.payload).unwrap();
        let (bad_final, _) = client_final("wrong", client_first_bare, &server_first);
        assert!(cont(&auth, conv, bad_final.as_bytes()).is_err());
        // unknown user and mechanism
        assert!(start(&auth, MECHANISM, b"n,,n=bob,r=x", false).is_err());
        assert!(start(&auth, "SCRAM-SHA-1", b"n,,n=alice,r=x", false).is_err());
    }
}
