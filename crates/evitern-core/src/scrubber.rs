use crate::error::Result;
use std::borrow::Cow;

const REDACTED: &str = "[REDACTED_SECRET]";
const HI: u64 = 0x8080_8080_8080_8080;
// Bitflags: 1=tok, 2=val, 4=lo, 8=up, 16=digit, 32=sym, 64=non_hex, 128=reject
const LUT: [u8; 256] = {
    let (mut t, mut i) = ([0u8; 256], 0);
    while i < 256 {
        let b = i as u8;
        let f = if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/') { 3 }
            else if matches!(b, b'.' | b'=') { 2 } else { 0 };
        let c = if b >= 128 || b == b'/' { 128 } else {
            (if !b.is_ascii_hexdigit() { 64 } else { 0 })
                | if b.is_ascii_lowercase() { 4 } else if b.is_ascii_uppercase() { 8 }
                  else if b.is_ascii_digit() { 16 } else { 32 }
        };
        t[i] = f | c;
        i += 1;
    }
    t
};

#[inline(always)] fn is_val(b: u8) -> bool { LUT[b as usize] & 2 != 0 }
#[inline(always)] fn has_byte(w: u64, b: u8) -> u64 {
    let x = w ^ (0x0101_0101_0101_0101u64 * u64::from(b));
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & HI
}

/// Single-pass fused 8-byte SWAR token scan + character-class bitmask.
#[inline(always)]
fn scan_tok_end(b: &[u8], mut i: usize, mut mask: u8) -> (usize, u8) {
    for &ch in b[i..].as_chunks::<8>().0 {
        let w = u64::from_ne_bytes(ch);
        if (w & HI) != 0 { break; }
        let dig = !w.wrapping_add(0x4646_4646_4646_4646) & w.wrapping_add(0x5050_5050_5050_5050) & HI;
        let lo = w | 0x2020_2020_2020_2020;
        let alp = !lo.wrapping_add(0x0505_0505_0505_0505) & lo.wrapping_add(0x1f1f_1f1f_1f1f_1f1f) & HI;
        if (dig | alp) != HI { break; }
        if dig != 0 { mask |= 16; }
        if alp != 0 {
            let am = alp >> 2;
            if (w & 0x2020_2020_2020_2020 & am) != 0 { mask |= 4; }
            if (!w & 0x2020_2020_2020_2020 & am) != 0 { mask |= 8; }
            let hex = !lo.wrapping_add(0x1919_1919_1919_1919) & lo.wrapping_add(0x1f1f_1f1f_1f1f_1f1f) & HI;
            if (dig | hex) != HI { mask |= 64; }
        }
        i += 8;
    }
    while i < b.len() {
        let f = LUT[b[i] as usize];
        if f & 1 == 0 { break; }
        mask |= f;
        i += 1;
    }
    (i, mask)
}

#[derive(Debug, Clone, Copy)]
pub struct SecretScrubber { min_entropy_bits: f64, min_secret_len: usize }

impl SecretScrubber {
    pub fn new() -> Result<Self> { Ok(Self { min_entropy_bits: 3.6, min_secret_len: 32 }) }
    pub fn scrub(&self, input: &str) -> String { self.scrub_cow(input).into_owned() }
    pub fn contains_secret(&self, input: &str) -> bool { matches!(self.scrub_cow(input), Cow::Owned(_)) }

    pub fn scrub_cow<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let (b, len) = (input.as_bytes(), input.len());
        let (mut out, mut last, mut i, mut safe_floor): (Option<String>, usize, usize, usize) = (None, 0, 0, 0);
        while i < len {
            let mut skipped = false;
            for &ch in b[i..].as_chunks::<8>().0 {
                let w = u64::from_ne_bytes(ch);
                if (w & HI) == 0
                    && (w.wrapping_sub(0x2121_2121_2121_2121) & HI) != 0
                    && (has_byte(w, b':') | has_byte(w, b'=') | has_byte(w, b'-') | has_byte(w, b'J')) == 0
                {
                    i += 8;
                    skipped = true;
                } else {
                    break;
                }
            }
            if i >= len { break; }
            let chunk_end = (i + 8).min(len);
            if skipped && i > safe_floor {
                let mut back = i;
                while back > safe_floor && is_val(b[back - 1]) { back -= 1; }
                if back > safe_floor && matches!(b[back - 1], b'\'' | b'"') { back -= 1; }
                while back > safe_floor && matches!(b[back - 1], b' ' | b'\t') { back -= 1; }
                if back > safe_floor && matches!(b[back - 1], b':' | b'=') { back -= 1; }
                while back > safe_floor && matches!(b[back - 1], b' ' | b'\t' | b'\r' | b'\n') { back -= 1; }
                while back > safe_floor && (LUT[b[back - 1] as usize] & 1) != 0 { back -= 1; }
                i = back;
            }
            while i < chunk_end {
                let c = b[i];
                let f0 = LUT[c as usize];
                if f0 & 1 == 0 {
                    if c == b':' && i + 9 < len && b[i + 1] == b'/' && b[i + 2] == b'/'
                        && let Some(e) = match_url_creds(b, i + 3)
                    { push_red(&mut out, input, &mut last, i + 3, e); i = e; safe_floor = e; continue; }
                    i += 1;
                    safe_floor = i;
                    continue;
                }
                if c == b'-' && b[i..].starts_with(b"-----BEGIN ") && let Some(e) = match_pem(b, i) {
                    push_red(&mut out, input, &mut last, i, e); i = e; safe_floor = e; continue;
                }
                let (end, mask) = scan_tok_end(b, i + 1, f0);
                let (tok, tlen) = (&b[i..end], end - i);
                if c == b'e' && tlen >= 12 && tok.starts_with(b"eyJ") && end < len && b[end] == b'.'
                    && let Some(e) = match_jwt(b, i, end)
                { push_red(&mut out, input, &mut last, i, e); i = e; safe_floor = e; continue; }
                if (5..=8).contains(&tlen) && end < len {
                    let nx = b[end];
                    match c | 32 {
                        b'b' if nx.is_ascii_whitespace()
                            && (tok.eq_ignore_ascii_case(b"bearer") || tok.eq_ignore_ascii_case(b"basic")) =>
                            if let Some(e) = match_auth(b, end) { push_red(&mut out, input, &mut last, i, e); i = e; safe_floor = e; continue; }
                        b'a' | b'p' | b's' | b't' if matches!(nx, b':' | b'=' | b' ' | b'\t') && is_kv(tok) =>
                            if let Some(e) = match_kv(b, end) { push_red(&mut out, input, &mut last, i, e); i = e; safe_floor = e; continue; }
                        _ => {}
                    }
                }
                if (tlen >= 18 && has_prefix(tok))
                    || (tlen >= self.min_secret_len && (mask & 128) == 0 && (mask & 64) != 0
                        && (mask & 48) != 0 && (mask & 60).count_ones() >= 3
                        && is_high_entropy(tok, self.min_entropy_bits))
                {
                    push_red(&mut out, input, &mut last, i, end);
                }
                i = end;
                safe_floor = end;
            }
        }
        match out { None => Cow::Borrowed(input), Some(mut s) => { s.push_str(&input[last..]); Cow::Owned(s) } }
    }
}

#[inline] fn push_red(out: &mut Option<String>, input: &str, last: &mut usize, start: usize, end: usize) {
    let dst = out.get_or_insert_with(|| String::with_capacity(input.len()));
    dst.push_str(&input[*last..start]);
    dst.push_str(REDACTED);
    *last = end;
}
fn find_sub(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    (from + n.len() <= h.len()).then(|| h[from..].windows(n.len()).position(|w| w == n).map(|p| p + from)).flatten()
}
fn match_pem(b: &[u8], i: usize) -> Option<usize> {
    let rem = &b[i..];
    let he = find_sub(rem, b"-----", 11)?;
    find_sub(&rem[11..he], b"PRIVATE KEY", 0)?;
    if let Some(ep) = find_sub(rem, b"-----END ", he + 5) && let Some(tl) = find_sub(rem, b"-----", ep + 9) {
        return Some(i + tl + 5);
    }
    Some(b.len())
}
fn match_url_creds(b: &[u8], start: usize) -> Option<usize> {
    let (mut j, mut col) = (start, None);
    while j < b.len() && !matches!(b[j], b'/' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'') {
        if b[j] == b':' && col.is_none() { col = Some(j); }
        else if b[j] == b'@' { return col.filter(|&c| c > start && j > c + 1).map(|_| j); }
        j += 1;
    }
    None
}
fn match_auth(b: &[u8], mut j: usize) -> Option<usize> {
    while j < b.len() && b[j].is_ascii_whitespace() { j += 1; }
    let s = j;
    while j < b.len() && is_val(b[j]) { j += 1; }
    (j - s >= 16).then_some(j)
}
fn is_kv(t: &[u8]) -> bool {
    [b"api_key".as_slice(), b"api-key", b"apikey", b"password", b"secret", b"token"]
        .iter().any(|k| t.eq_ignore_ascii_case(k))
}
fn match_kv(b: &[u8], mut j: usize) -> Option<usize> {
    while j < b.len() && matches!(b[j], b' ' | b'\t') { j += 1; }
    if j >= b.len() || !matches!(b[j], b':' | b'=') { return None; }
    j += 1;
    while j < b.len() && matches!(b[j], b' ' | b'\t') { j += 1; }
    let q = (j < b.len() && matches!(b[j], b'\'' | b'"')).then(|| { let ch = b[j]; j += 1; ch });
    let vs = j;
    while j < b.len() && is_val(b[j]) { j += 1; }
    (j - vs >= 16).then_some(if q.is_some() && j < b.len() && Some(b[j]) == q { j + 1 } else { j })
}
fn match_jwt(b: &[u8], start: usize, d0: usize) -> Option<usize> {
    if d0 - start < 12 || !b[d0 + 1..].starts_with(b"eyJ") { return None; }
    let scan = |mut j: usize| { while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'_' | b'-')) { j += 1; } j };
    let d1 = scan(d0 + 1);
    if d1 >= b.len() || b[d1] != b'.' || d1 - d0 <= 12 { return None; }
    let d2 = scan(d1 + 1);
    (d2 - d1 > 12).then_some(d2)
}
fn has_prefix(t: &[u8]) -> bool {
    match t[0] {
        b's' => (t.starts_with(b"sk-") && t.len() >= 19) || (t.starts_with(b"sk_live_") && t.len() >= 20),
        b'r' => t.starts_with(b"rk_live_") && t.len() >= 20,
        b'g' => (t.len() >= 24 && t[1] == b'h' && t[3] == b'_' && b"pousr".contains(&t[2]))
            || (t.starts_with(b"glpat-") && t.len() >= 20)
            || (t.starts_with(b"github_pat_") && t.len() >= 22),
        b'A' => ((t.starts_with(b"AKIA") || t.starts_with(b"ASIA")) && t.len() >= 20 && t[4..20].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
            || (t.starts_with(b"AIza") && t.len() >= 35),
        b'o' => t.starts_with(b"oc_") && t[3..].starts_with(b"sk_") && t.len() >= 22,
        b'h' => t.starts_with(b"hf_") && t.len() >= 25,
        b'x' => (t.starts_with(b"xox") && t.len() >= 20 && b"bpoar".contains(&t[3]) && t[4] == b'-')
            || (t.starts_with(b"xapp-") && t.len() >= 20),
        b'n' => t.starts_with(b"npm_") && t.len() >= 24,
        b'p' => t.starts_with(b"pypi-") && t.len() >= 20,
        b'w' => t.starts_with(b"whsec_") && t.len() >= 20,
        b'd' => t.starts_with(b"dop_v1_") && t.len() >= 20,
        _ => false,
    }
}
fn is_high_entropy(t: &[u8], min_bits: f64) -> bool {
    let mut freq = [0u32; 128];
    for &c in t { freq[c as usize] += 1; }
    let n = t.len() as f64;
    freq.iter().filter(|&&c| c > 0).map(|&c| { let p = c as f64 / n; -p * p.log2() }).sum::<f64>() >= min_bits
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_api_keys_and_high_entropy_tokens_without_touching_hashes() -> Result<()> {
        let s = SecretScrubber::new()?;
        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let out = s.scrub(&format!("k=sk-test-ABCDEFGHIJKLMNOPQRSTUVWX h={sha} id=DefaultHttpConnectionPoolManagerConfigFactoryImpl"));
        assert!(!out.contains("sk-test-") && out.contains(sha) && out.contains("DefaultHttpConnectionPoolManagerConfigFactoryImpl"));
        assert!(!s.scrub("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c").contains("eyJhbG"));
        assert!(!s.scrub("Authorization: Basic dXNlcjpzdXBlcl9zZWNyZXRfcGFzc3dvcmQ=").contains("dXNlc"));
        assert!(!s.scrub("https://alice:s3cr3tP4ss!@db.internal/app").contains("s3cr3t"));
        assert!(!s.scrub("hf_AbCdEfGhIjKlMnOpQrStUvWxYz012345").contains("hf_AbC"));
        assert!(!s.scrub("-----BEGIN PGP PRIVATE KEY BLOCK-----\nsecret\n-----END PGP PRIVATE KEY BLOCK-----").contains("secret"));
        assert!(!s.scrub("sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWX").contains("sk-ant-"));
        assert!(!s.scrub("github_pat_11ABCDEFG01234567890").contains("github_pat_"));
        assert!(!s.scrub("pypi-AgEIcHlwaS5vcmcCJDEyMzQ1Njc4").contains("pypi-"));
        assert!(!s.scrub("whsec_abcdef0123456789abcdef012345").contains("whsec_"));
        assert!(!s.scrub("ASIAIOSFODNN7EXAMPLE").contains("ASIAIOSF"));
        assert!(!s.scrub("xapp-1-A0123456789-0123456789").contains("xapp-"));
        assert!(!s.scrub("dop_v1_abcdef0123456789abcdef0123").contains("dop_v1_"));
        assert!(!s.scrub(&format!("{}{}", "rk_live_", "abcdef0123456789abcdef01")).contains("rk_live_"));
        assert!(!s.scrub(&format!("{}{}", "sk_live_", "abcdef0123456789abcdef01")).contains("sk_live_"));
        assert!(matches!(s.scrub_cow("clean text 12345"), Cow::Borrowed(_)));
        Ok(())
    }
}
