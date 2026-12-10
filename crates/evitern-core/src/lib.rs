pub mod config;
pub mod error;
pub mod kv_cache;
pub mod ledger;
pub mod mcp;
pub mod optchat;
pub mod orchestrator;
pub mod prompt;
pub mod scrubber;
pub mod thinking;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub use config::*;
pub use error::{EviternError, Result};
pub use kv_cache::*;
pub use ledger::*;
pub use mcp::*;
pub use optchat::*;
pub use orchestrator::*;
pub use prompt::*;
pub use scrubber::SecretScrubber;
pub use thinking::*;

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn unique_id() -> String {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{ns:016x}-{:08x}-{seq:06x}", std::process::id())
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = vec![0u8; bytes.len() * 2];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    String::from_utf8(out).unwrap_or_default()
}

pub fn now_rfc3339() -> String {
    let secs = now_unix_secs();
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe as i64 + era * 400 + i64::from(m <= 2);
    let r = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        r / 3600,
        (r % 3600) / 60,
        r % 60
    )
}

pub fn canonical_rel_path(raw: &str) -> Result<String> {
    let bs = raw.as_bytes();
    if bs.is_empty()
        || bs.contains(&0)
        || bs[0] == b'/'
        || bs[0] == b'\\'
        || (bs.len() >= 2 && bs[0].is_ascii_alphabetic() && bs[1] == b':')
    {
        return Err(EviternError::WritePathDenied {
            path: raw.to_owned(),
        });
    }
    let mut parts = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(EviternError::WritePathDenied {
                    path: raw.to_owned(),
                });
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(EviternError::WritePathDenied {
            path: raw.to_owned(),
        });
    }
    Ok(parts.join("/"))
}

pub fn is_path_allowed(norm_rel: &str, allowlist: &[String]) -> bool {
    if allowlist.is_empty() {
        return false;
    }
    let n = norm_rel.to_ascii_lowercase();
    allowlist.iter().any(|e| {
        let e = e.trim();
        e == "*"
            || canonical_rel_path(e).ok().is_some_and(|p| {
                let p = p.to_ascii_lowercase();
                n == p || n.starts_with(&format!("{p}/"))
            })
    })
}
