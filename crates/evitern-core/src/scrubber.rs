use regex::Regex;

use crate::error::Result;

const REDACTED: &str = "[REDACTED_SECRET]";

/// Host-enforced secret scrubber: regex + Shannon-entropy redaction applied
/// before persisting to SQLite WAL, writing logs, or transmitting to LLM APIs.
#[derive(Debug, Clone)]
pub struct SecretScrubber {
    patterns: Vec<Regex>,
    token_word: Regex,
    min_entropy_bits: f64,
    min_secret_len: usize,
}

impl SecretScrubber {
    pub fn new() -> Result<Self> {
        let raw_patterns = [
            r"sk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_\-]{16,}",
            r"[a-z]{2,4}_sk_[A-Za-z0-9_\-]{16,}",
            r"gh[pousr]_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            r"AIza[0-9A-Za-z_\-]{30,}",
            r"AKIA[0-9A-Z]{16}",
            r"xox[baprs]-[0-9A-Za-z\-]{16,}",
            r"(?i)(?:bearer\s+)[A-Za-z0-9._\-]{20,}",
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
            r"(?i)(?:api[_-]?key|secret|token|password)\s*[:=]\s*['\x22]?[A-Za-z0-9_\-\.+/=]{16,}['\x22]?",
        ];
        let mut patterns = Vec::with_capacity(raw_patterns.len());
        for pat in raw_patterns {
            patterns.push(Regex::new(pat)?);
        }
        let token_word = Regex::new(r"[A-Za-z0-9_\-+/=]{24,}")?;
        Ok(Self {
            patterns,
            token_word,
            min_entropy_bits: 4.3,
            min_secret_len: 28,
        })
    }

    pub fn scrub(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for re in &self.patterns {
            out = re.replace_all(&out, REDACTED).into_owned();
        }
        let replaced = self
            .token_word
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let tok = &caps[0];
                if is_high_entropy_secret(tok, self.min_secret_len, self.min_entropy_bits) {
                    REDACTED.to_owned()
                } else {
                    tok.to_owned()
                }
            });
        replaced.into_owned()
    }

    pub fn contains_secret(&self, input: &str) -> bool {
        self.scrub(input) != input
    }
}

fn is_high_entropy_secret(token: &str, min_len: usize, min_entropy: f64) -> bool {
    if token.len() < min_len {
        return false;
    }
    // Exclude ordinary SHA-256 / BLAKE3 lowercase hex digests and file paths/identifiers
    if token
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return false;
    }
    let has_upper = token.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = token.bytes().any(|b| b.is_ascii_lowercase());
    let has_digit = token.bytes().any(|b| b.is_ascii_digit());
    if !(has_upper && has_lower && has_digit) {
        return false;
    }
    shannon_entropy(token.as_bytes()) >= min_entropy
}

pub fn shannon_entropy(bytes: &[u8]) -> f64 {
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for &b in bytes {
        counts[usize::from(b)] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0;
    for count in counts {
        if count > 0 {
            let p = f64::from(count) / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys_and_high_entropy_tokens_without_touching_hashes() -> Result<()> {
        let scrubber = SecretScrubber::new()?;
        let synth_key = concat!("sk-", "proj-", "AbCdEf1234567890GhIjKlMnOpQrStUv");
        let text = format!("key={synth_key} and xx_sk_synthetic_test_token_1234567890");
        let scrubbed = scrubber.scrub(&text);
        assert!(!scrubbed.contains(concat!("sk-", "proj-")));
        assert!(!scrubbed.contains("xx_sk_"));
        assert!(scrubbed.contains(REDACTED));

        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(scrubber.scrub(sha), sha);
        Ok(())
    }
}
