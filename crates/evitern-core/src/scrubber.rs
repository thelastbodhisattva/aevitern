use crate::error::Result;
use std::borrow::Cow;

const REDACTED: &str = "[REDACTED_SECRET]";
const TOK_LUT: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let b = i as u8;
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/') {
            t[i] = 1;
        }
        i += 1;
    }
    t
};

#[inline(always)]
fn is_tok(b: u8) -> bool {
    TOK_LUT[b as usize] != 0
}
#[inline(always)]
fn is_val(b: u8) -> bool {
    TOK_LUT[b as usize] != 0 || matches!(b, b'.' | b'=')
}

#[derive(Debug, Clone, Copy)]
pub struct SecretScrubber {
    min_entropy_bits: f64,
    min_secret_len: usize,
}

impl SecretScrubber {
    pub fn new() -> Result<Self> {
        Ok(Self {
            min_entropy_bits: 3.6,
            min_secret_len: 32,
        })
    }
    pub fn scrub(&self, input: &str) -> String {
        self.scrub_cow(input).into_owned()
    }
    pub fn contains_secret(&self, input: &str) -> bool {
        matches!(self.scrub_cow(input), Cow::Owned(_))
    }

    pub fn scrub_cow<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let (b, len) = (input.as_bytes(), input.len());
        let (mut out, mut last, mut i): (Option<String>, usize, usize) = (None, 0, 0);
        while i < len {
            let c = b[i];
            if !is_tok(c) {
                if c == b':'
                    && i + 9 < len
                    && b[i + 1] == b'/'
                    && b[i + 2] == b'/'
                    && let Some(e) = match_url_creds(b, i + 3)
                {
                    push_red(&mut out, input, &mut last, i + 3, e);
                    i = e;
                    continue;
                }
                i += 1;
                continue;
            }
            if c == b'-'
                && b[i..].starts_with(b"-----BEGIN ")
                && let Some(e) = match_pem(b, i)
            {
                push_red(&mut out, input, &mut last, i, e);
                i = e;
                continue;
            }
            let mut end = i + 1;
            while end < len && is_tok(b[end]) {
                end += 1;
            }
            let (tok, tlen) = (&b[i..end], end - i);
            if c == b'e'
                && tlen >= 12
                && tok.starts_with(b"eyJ")
                && end < len
                && b[end] == b'.'
                && let Some(e) = match_jwt(b, i, end)
            {
                push_red(&mut out, input, &mut last, i, e);
                i = e;
                continue;
            }
            if (5..=8).contains(&tlen) {
                if (tok.eq_ignore_ascii_case(b"bearer") || tok.eq_ignore_ascii_case(b"basic"))
                    && let Some(e) = match_auth(b, end)
                {
                    push_red(&mut out, input, &mut last, i, e);
                    i = e;
                    continue;
                }
                if is_kv(tok)
                    && let Some(e) = match_kv(b, end)
                {
                    push_red(&mut out, input, &mut last, i, e);
                    i = e;
                    continue;
                }
            }
            if (tlen >= 18 && has_prefix(tok))
                || (tlen >= self.min_secret_len && is_high_entropy(tok, self.min_entropy_bits))
            {
                push_red(&mut out, input, &mut last, i, end);
            }
            i = end;
        }
        match out {
            None => Cow::Borrowed(input),
            Some(mut s) => {
                s.push_str(&input[last..]);
                Cow::Owned(s)
            }
        }
    }
}

#[inline]
fn push_red(out: &mut Option<String>, input: &str, last: &mut usize, start: usize, end: usize) {
    let dst = out.get_or_insert_with(|| String::with_capacity(input.len()));
    dst.push_str(&input[*last..start]);
    dst.push_str(REDACTED);
    *last = end;
}

fn find_sub(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    (from + n.len() <= h.len())
        .then(|| {
            h[from..]
                .windows(n.len())
                .position(|w| w == n)
                .map(|p| p + from)
        })
        .flatten()
}

fn match_pem(b: &[u8], i: usize) -> Option<usize> {
    let rem = &b[i..];
    let he = find_sub(rem, b"-----", 11)?;
    find_sub(&rem[11..he], b"PRIVATE KEY", 0)?;
    if let Some(ep) = find_sub(rem, b"-----END ", he + 5)
        && let Some(tl) = find_sub(rem, b"-----", ep + 9)
    {
        return Some(i + tl + 5);
    }
    Some(b.len())
}

fn match_url_creds(b: &[u8], start: usize) -> Option<usize> {
    let (mut j, mut col) = (start, None);
    while j < b.len() && !matches!(b[j], b'/' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'') {
        if b[j] == b':' && col.is_none() {
            col = Some(j);
        } else if b[j] == b'@' {
            return col.filter(|&c| c > start && j > c + 1).map(|_| j);
        }
        j += 1;
    }
    None
}

fn match_auth(b: &[u8], mut j: usize) -> Option<usize> {
    if j >= b.len() || !b[j].is_ascii_whitespace() {
        return None;
    }
    while j < b.len() && b[j].is_ascii_whitespace() {
        j += 1;
    }
    let s = j;
    while j < b.len() && is_val(b[j]) {
        j += 1;
    }
    (j - s >= 16).then_some(j)
}

fn is_kv(t: &[u8]) -> bool {
    t.eq_ignore_ascii_case(b"api_key")
        || t.eq_ignore_ascii_case(b"api-key")
        || t.eq_ignore_ascii_case(b"apikey")
        || t.eq_ignore_ascii_case(b"password")
        || t.eq_ignore_ascii_case(b"secret")
        || t.eq_ignore_ascii_case(b"token")
}

fn match_kv(b: &[u8], mut j: usize) -> Option<usize> {
    while j < b.len() && matches!(b[j], b' ' | b'\t') {
        j += 1;
    }
    if j >= b.len() || !matches!(b[j], b':' | b'=') {
        return None;
    }
    j += 1;
    while j < b.len() && matches!(b[j], b' ' | b'\t') {
        j += 1;
    }
    let q = (j < b.len() && matches!(b[j], b'\'' | b'"')).then(|| {
        let ch = b[j];
        j += 1;
        ch
    });
    let vs = j;
    while j < b.len() && is_val(b[j]) {
        j += 1;
    }
    (j - vs >= 16).then_some(if q.is_some() && j < b.len() && Some(b[j]) == q {
        j + 1
    } else {
        j
    })
}

fn match_jwt(b: &[u8], start: usize, d0: usize) -> Option<usize> {
    if d0 - start < 12 || !b[d0 + 1..].starts_with(b"eyJ") {
        return None;
    }
    let mut j = d0 + 1;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'_' | b'-')) {
        j += 1;
    }
    if j >= b.len() || b[j] != b'.' || j - d0 <= 12 {
        return None;
    }
    let d1 = j;
    j += 1;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'_' | b'-')) {
        j += 1;
    }
    (j - d1 > 12).then_some(j)
}

fn has_prefix(t: &[u8]) -> bool {
    match t[0] {
        b's' => t.starts_with(b"sk-") && t.len() >= 19,
        b'g' => {
            (t.starts_with(b"ghp_")
                || t.starts_with(b"gho_")
                || t.starts_with(b"ghu_")
                || t.starts_with(b"ghs_")
                || t.starts_with(b"ghr_"))
                && t.len() >= 24
                || t.starts_with(b"glpat-") && t.len() >= 20
        }
        b'A' => {
            (t.starts_with(b"AKIA")
                && t.len() >= 20
                && t[4..20]
                    .iter()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
                || t.starts_with(b"AIza") && t.len() >= 35
        }
        b'o' => t.starts_with(b"oc_") && t[3..].starts_with(b"sk_") && t.len() >= 22,
        b'h' => t.starts_with(b"hf_") && t.len() >= 25,
        b'x' => t.starts_with(b"xox") && t.len() >= 20 && b"bpoar".contains(&t[3]) && t[4] == b'-',
        b'n' => t.starts_with(b"npm_") && t.len() >= 24,
        _ => false,
    }
}

/// Early-exit entropy check: rejects pure-letter identifiers and hex hashes before building freq histogram.
fn is_high_entropy(t: &[u8], min_bits: f64) -> bool {
    let (mut lo, mut up, mut di, mut sy, mut all_hex) = (false, false, false, false, true);
    for &c in t {
        if c >= 128 || c == b'/' {
            return false;
        }
        if !c.is_ascii_hexdigit() {
            all_hex = false;
        }
        if c.is_ascii_lowercase() {
            lo = true;
        } else if c.is_ascii_uppercase() {
            up = true;
        } else if c.is_ascii_digit() {
            di = true;
        } else {
            sy = true;
        }
    }
    if all_hex || (!di && !sy) || (u8::from(lo) + u8::from(up) + u8::from(di) + u8::from(sy)) < 3 {
        return false;
    }
    let mut freq = [0u32; 128];
    for &c in t {
        freq[c as usize] += 1;
    }
    let n = t.len() as f64;
    freq.iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum::<f64>()
        >= min_bits
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_api_keys_and_high_entropy_tokens_without_touching_hashes() -> Result<()> {
        let s = SecretScrubber::new()?;
        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let out = s.scrub(&format!("k=sk-test-ABCDEFGHIJKLMNOPQRSTUVWX h={sha} id=DefaultHttpConnectionPoolManagerConfigFactoryImpl"));
        assert!(
            !out.contains("sk-test-")
                && out.contains(sha)
                && out.contains("DefaultHttpConnectionPoolManagerConfigFactoryImpl")
        );
        assert!(!s.scrub("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c").contains("eyJhbG"));
        assert!(
            !s.scrub("Authorization: Basic dXNlcjpzdXBlcl9zZWNyZXRfcGFzc3dvcmQ=")
                .contains("dXNlc")
        );
        assert!(
            !s.scrub("https://alice:s3cr3tP4ss!@db.internal/app")
                .contains("s3cr3t")
        );
        assert!(
            !s.scrub("hf_AbCdEfGhIjKlMnOpQrStUvWxYz012345")
                .contains("hf_AbC")
        );
        assert!(
            !s.scrub(
                "-----BEGIN PGP PRIVATE KEY BLOCK-----\nsecret\n-----END PGP PRIVATE KEY BLOCK-----"
            )
            .contains("secret")
        );
        Ok(())
    }
}
