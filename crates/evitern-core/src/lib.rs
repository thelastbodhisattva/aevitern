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

use std::borrow::Cow;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use {
    config::*,
    error::{EviternError, Result},
    kv_cache::*,
    ledger::*,
    mcp::*,
    optchat::*,
    orchestrator::*,
    prompt::*,
    scrubber::*,
    thinking::*,
};

static ID_SEQ: AtomicU64 = AtomicU64::new(1);
const HEX: &[u8; 16] = b"0123456789abcdef";

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn unique_id_buf() -> [u8; 32] {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = std::process::id();
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut buf = [0u8; 32];
    for i in 0..16 {
        buf[15 - i] = HEX[((ns >> (i * 4)) & 0xf) as usize];
    }
    buf[16] = b'-';
    for i in 0..8 {
        buf[24 - i] = HEX[((pid >> (i * 4)) & 0xf) as usize];
    }
    buf[25] = b'-';
    for i in 0..6 {
        buf[31 - i] = HEX[((seq >> (i * 4)) & 0xf) as usize];
    }
    buf
}

pub fn unique_id() -> String {
    String::from_utf8(unique_id_buf().to_vec()).unwrap_or_default()
}

pub fn hex_lower_32(bytes: &[u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0xf) as usize];
    }
    out
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = vec![0u8; bytes.len() * 2];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0xf) as usize];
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
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = (yoe as i64 + era * 400 + i64::from(m <= 2)) as u64;
    let r = s % 86_400;
    let d2 = |v: u64| [b'0' + (v / 10) as u8, b'0' + (v % 10) as u8];
    let (c, y2, mo, da) = (d2(y / 100), d2(y % 100), d2(m), d2(d));
    let (h, mi, se) = (d2(r / 3600), d2((r % 3600) / 60), d2(r % 60));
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
    let stem = bs
        .iter()
        .position(|&b| b == b'.')
        .map_or(bs, |dot| &bs[..dot]);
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

pub fn set_owner_only_perms(path: &Path, is_dir: bool) -> std::io::Result<()> {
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

#[inline]
pub fn floor_utf8(s: &str, max_b: usize) -> usize {
    let mut i = max_b.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[inline]
pub fn ceil_utf8(s: &str, min_b: usize) -> usize {
    let mut i = min_b.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

pub fn strip_markdown_fence(raw: &str) -> &str {
    let t = raw.trim();
    let Some(rest) = t.strip_prefix("```") else {
        return t;
    };
    let body = rest.find('\n').map_or(rest, |nl| &rest[nl + 1..]);
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

pub fn extract_codemode_blocks(text: &str) -> Vec<&str> {
    let (mut out, mut open_start, mut keep, mut pos) = (Vec::new(), None, false, 0usize);
    for seg in text.split_inclusive('\n') {
        if let Some(rest) = seg.trim_start().strip_prefix("```") {
            let lang = rest.trim();
            if let Some(st) = open_start {
                if lang.is_empty() {
                    let body = text[st..pos].trim();
                    if keep && !body.is_empty() {
                        out.push(body);
                    }
                    (open_start, keep) = (None, false);
                }
            } else if !lang.contains('`') {
                keep = lang.eq_ignore_ascii_case("codemode")
                    || lang.eq_ignore_ascii_case("js")
                    || lang.eq_ignore_ascii_case("javascript")
                    || lang.eq_ignore_ascii_case("ts")
                    || lang.eq_ignore_ascii_case("typescript");
                open_start = Some(pos + seg.len());
            }
        }
        pos += seg.len();
    }
    out
}

fn glob_match_slice<T: Copy + PartialEq + PartialOrd>(p: &[T], t: &[T], sp_ch: [T; 8]) -> bool {
    let [star, q, lb, rb, bang, caret, dash, bs] = sp_ch;
    let (mut pi, mut ti, mut sp, mut st) = (0usize, 0usize, None, 0usize);
    while ti < t.len() {
        let step = match p.get(pi).copied() {
            Some(c) if c == star => {
                (sp, st, pi) = (Some(pi), ti, pi + 1);
                continue;
            }
            Some(c) if c == q => Some(1),
            Some(c) if c == lb => {
                let neg = p.get(pi + 1).is_some_and(|&x| x == bang || x == caret);
                let (sj, mut hit, mut res) = (pi + 1 + usize::from(neg), false, None);
                let mut j = sj;
                while j < p.len() {
                    if p[j] == rb && j > sj {
                        res = (hit ^ neg).then_some(j + 1 - pi);
                        break;
                    }
                    j += usize::from(p[j] == bs && j + 1 < p.len());
                    let (c1, k) = (p[j], j + 1);
                    if k + 1 < p.len() && p[k] == dash && p[k + 1] != rb {
                        j = k + 1 + usize::from(p[k + 1] == bs && k + 2 < p.len());
                        (hit, j) = (hit || (c1..=p[j]).contains(&t[ti]), j + 1);
                    } else {
                        (hit, j) = (hit || c1 == t[ti], k);
                    }
                }
                res
            }
            Some(c) if c == bs && p.get(pi + 1) == Some(&t[ti]) => Some(2),
            Some(c) if c != bs && c == t[ti] => Some(1),
            _ => None,
        };
        if let Some(k) = step {
            (pi, ti) = (pi + k, ti + 1);
        } else if let Some(s) = sp {
            (pi, st, ti) = (s + 1, st + 1, st + 1);
        } else {
            return false;
        }
    }
    p.get(pi..).is_some_and(|r| r.iter().all(|&c| c == star))
}

pub fn glob_match(pat: &str, text: &str) -> bool {
    if pat.is_ascii() && text.is_ascii() {
        return glob_match_slice(pat.as_bytes(), text.as_bytes(), *b"*?[]!^-\\");
    }
    let (p, t): (Vec<char>, Vec<char>) = (pat.chars().collect(), text.chars().collect());
    glob_match_slice(&p, &t, ['*', '?', '[', ']', '!', '^', '-', '\\'])
}

#[inline]
pub fn is_retryable_fs_lock_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

pub fn atomic_write_bytes(path: &Path, data: &[u8], owner_only: bool) -> Result<()> {
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p)?;
    }
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!("{fname}.evitern.{}.tmp", unique_id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if owner_only {
            opts.mode(0o600);
        } else if let Ok(m) = std::fs::metadata(path) {
            opts.mode(m.permissions().mode() & 0o777);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = owner_only;
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    let mut rename_res = std::fs::rename(&tmp, path);
    for attempt in 0..10u32 {
        let Err(ref e) = rename_res else {
            break;
        };
        if !is_retryable_fs_lock_error(e) {
            break;
        }
        let backoff_ms = 2u64.saturating_mul(1u64 << attempt.min(6)).min(100);
        std::thread::sleep(Duration::from_millis(backoff_ms));
        rename_res = std::fs::rename(&tmp, path);
    }
    if let Err(e) = rename_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    #[cfg(unix)]
    if let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Ok(dir) = std::fs::File::open(p)
    {
        let _ = dir.sync_all();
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
    let normalized_sep: Cow<'_, str> = if bs.contains(&b'\\') {
        Cow::Owned(raw.replace('\\', "/"))
    } else {
        Cow::Borrowed(raw)
    };
    let mut parts: Vec<&str> = Vec::new();
    for comp in Path::new(normalized_sep.as_ref()).components() {
        match comp {
            std::path::Component::Normal(os) => {
                let s = os.to_str().ok_or_else(denied)?;
                if is_bad_segment(s) {
                    return Err(denied());
                }
                parts.push(s);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return Err(denied()),
        }
    }
    if parts.is_empty() {
        return Err(denied());
    }
    let joined = parts.join("/");
    if joined == raw {
        Ok(Cow::Borrowed(raw))
    } else {
        Ok(Cow::Owned(joined))
    }
}

pub fn canonical_rel_path(raw: &str) -> Result<String> {
    canonical_rel_path_cow(raw).map(Cow::into_owned)
}

pub fn is_internal_read_blocked(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    norm.split('/')
        .any(|seg| seg.eq_ignore_ascii_case(".git") || seg.eq_ignore_ascii_case(".evitern"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_fs_lock_error_recognizes_ntfs_sharing_and_lock_violations() {
        assert!(is_retryable_fs_lock_error(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )));
        assert!(is_retryable_fs_lock_error(
            &std::io::Error::from_raw_os_error(5)
        ));
        assert!(is_retryable_fs_lock_error(
            &std::io::Error::from_raw_os_error(32)
        ));
        assert!(is_retryable_fs_lock_error(
            &std::io::Error::from_raw_os_error(33)
        ));
        assert!(!is_retryable_fs_lock_error(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing",
        )));
    }

    #[test]
    fn atomic_write_bytes_retries_through_transient_exclusive_lock() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_atomic_lock_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        let target = dir.join("state.json");
        atomic_write_bytes(&target, b"v1", false)?;

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&target)?;
            let releaser = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(25));
                drop(locked);
            });
            atomic_write_bytes(&target, b"v2-after-ntfs-32", false)?;
            let _ = releaser.join();
            assert_eq!(std::fs::read(&target)?, b"v2-after-ntfs-32");
        }
        #[cfg(not(windows))]
        {
            atomic_write_bytes(&target, b"v2", false)?;
            assert_eq!(std::fs::read(&target)?, b"v2");
        }

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn glob_match_and_extract_codemode_blocks_handle_edge_cases() {
        assert!(glob_match("*.go", "main.go"));
        assert!(glob_match("src/[a-c]?.rs", "src/b1.rs"));
        assert!(!glob_match("src/[!a-c]?.rs", "src/b1.rs"));
        assert!(glob_match("foo*bar", "foobar"));
        assert!(!glob_match("*.rs", "main.go"));

        let text = "intro\n```CODEMODE\ntools.read_file('a.go');\n```\n```python\nx=1\n```\n```js\ntools.run_cmd('go test');\n```\n";
        assert_eq!(
            extract_codemode_blocks(text),
            vec!["tools.read_file('a.go');", "tools.run_cmd('go test');"]
        );
    }

    #[test]
    fn internal_read_blocked_rejects_git_and_evitern_paths() {
        for blocked in [
            ".git",
            ".git/config",
            ".GIT\\HEAD",
            "sub/.git/index",
            ".evitern/ledger.sqlite",
            "a/b/.evitern/cache",
        ] {
            assert!(is_internal_read_blocked(blocked), "must block {blocked}");
        }
        for allowed in [
            "src/lib.rs",
            ".github/workflows/ci.yml",
            ".gitignore",
            "docs/evitern.md",
        ] {
            assert!(!is_internal_read_blocked(allowed), "must allow {allowed}");
        }
    }
}
