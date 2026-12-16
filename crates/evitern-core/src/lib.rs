macro_rules! pub_mods { ($($m:ident),+ $(,)?) => { $(pub mod $m;)+ }; }
pub_mods!(
    config,
    error,
    kv_cache,
    ledger,
    mcp,
    optchat,
    orchestrator,
    prompt,
    scrubber,
    thinking
);
use std::{
    borrow::Cow,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
pub use {
    config::*,
    error::{EviternError, Result},
    kv_cache::*,
    ledger::*,
    mcp::*,
    optchat::*,
    orchestrator::*,
    prompt::*,
    scrubber::SecretScrubber,
    thinking::*,
};

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn unique_id_buf() -> [u8; 32] {
    const H: &[u8; 16] = b"0123456789abcdef";
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = std::process::id();
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut buf = [0u8; 32];
    for i in 0..16 {
        buf[15 - i] = H[((ns >> (i * 4)) & 0xf) as usize];
    }
    buf[16] = b'-';
    for i in 0..8 {
        buf[24 - i] = H[((pid >> (i * 4)) & 0xf) as usize];
    }
    buf[25] = b'-';
    for i in 0..6 {
        buf[31 - i] = H[((seq >> (i * 4)) & 0xf) as usize];
    }
    buf
}

pub fn unique_id() -> String {
    String::from_utf8(unique_id_buf().to_vec()).unwrap_or_default()
}

pub fn hex_lower_32(bytes: &[u8; 32]) -> [u8; 64] {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (i, &b) in bytes.iter().enumerate() {
        (out[i * 2], out[i * 2 + 1]) = (H[(b >> 4) as usize], H[(b & 0xf) as usize]);
    }
    out
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut out = vec![0u8; bytes.len() * 2];
    for (i, &b) in bytes.iter().enumerate() {
        (out[i * 2], out[i * 2 + 1]) = (H[(b >> 4) as usize], H[(b & 0xf) as usize]);
    }
    String::from_utf8(out).unwrap_or_default()
}

pub fn now_rfc3339_buf() -> [u8; 20] {
    let s = now_unix_secs();
    let z = (s / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let (y, r) = (
        (yoe as i64 + era * 400 + i64::from(m <= 2)) as u64,
        s % 86_400,
    );
    let d2 = |v: u64| [b'0' + (v / 10) as u8, b'0' + (v % 10) as u8];
    let (c, y2, mo, da, h, mi, se) = (
        d2(y / 100),
        d2(y % 100),
        d2(m),
        d2(d),
        d2(r / 3600),
        d2((r % 3600) / 60),
        d2(r % 60),
    );
    [
        c[0], c[1], y2[0], y2[1], b'-', mo[0], mo[1], b'-', da[0], da[1], b'T', h[0], h[1], b':',
        mi[0], mi[1], b':', se[0], se[1], b'Z',
    ]
}

pub fn now_rfc3339() -> String {
    String::from_utf8(now_rfc3339_buf().to_vec()).unwrap_or_default()
}

#[inline]
fn is_bad_segment(seg: &str) -> bool {
    let bs = seg.as_bytes();
    if bs.is_empty() || bs.contains(&b':') || matches!(bs.last(), Some(b'.' | b' ')) {
        return true;
    }
    let stem = match bs.iter().position(|&b| b == b'.') {
        Some(dot) => &bs[..dot],
        None => bs,
    };
    match stem.len() {
        3 => {
            stem.eq_ignore_ascii_case(b"CON")
                || stem.eq_ignore_ascii_case(b"PRN")
                || stem.eq_ignore_ascii_case(b"AUX")
                || stem.eq_ignore_ascii_case(b"NUL")
        }
        4 => {
            (stem[..3].eq_ignore_ascii_case(b"COM") || stem[..3].eq_ignore_ascii_case(b"LPT"))
                && (b'1'..=b'9').contains(&stem[3])
        }
        _ => false,
    }
}

pub fn set_owner_only_perms(path: &std::path::Path, is_dir: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, is_dir);
    }
    Ok(())
}

pub fn canonical_rel_path_cow(raw: &str) -> Result<Cow<'_, str>> {
    let bs = raw.as_bytes();
    let denied = || EviternError::WritePathDenied {
        path: raw.to_owned(),
    };
    if bs.is_empty() || bs.contains(&0) || bs.contains(&b':') || matches!(bs[0], b'/' | b'\\') {
        return Err(denied());
    }
    if !bs.contains(&b'\\') && *bs.last().unwrap_or(&0) != b'/' {
        let (mut clean, mut seg_start, mut i) = (true, 0, 0);
        while i < bs.len() {
            if bs[i] == b'/' {
                if i == seg_start {
                    clean = false;
                    break;
                }
                let seg = &raw[seg_start..i];
                if seg == "." {
                    clean = false;
                    break;
                }
                if seg == ".." || is_bad_segment(seg) {
                    return Err(denied());
                }
                seg_start = i + 1;
            }
            i += 1;
        }
        if clean {
            let last = &raw[seg_start..];
            if last == ".." {
                return Err(denied());
            }
            if last != "." {
                if is_bad_segment(last) {
                    return Err(denied());
                }
                return Ok(Cow::Borrowed(raw));
            }
        }
    }
    let mut parts = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => return Err(denied()),
            s => {
                if is_bad_segment(s) {
                    return Err(denied());
                }
                parts.push(s);
            }
        }
    }
    if parts.is_empty() {
        Err(denied())
    } else {
        Ok(Cow::Owned(parts.join("/")))
    }
}

pub fn canonical_rel_path(raw: &str) -> Result<String> {
    canonical_rel_path_cow(raw).map(Cow::into_owned)
}

pub fn is_path_allowed(norm_rel: &str, allowlist: &[String]) -> bool {
    allowlist.iter().any(|e| {
        let e = e.trim();
        e == "*"
            || canonical_rel_path_cow(e).ok().is_some_and(|p| {
                norm_rel.len() >= p.len()
                    && norm_rel.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
                    && (norm_rel.len() == p.len() || norm_rel.as_bytes()[p.len()] == b'/')
            })
    })
}
