use std::fmt;

pub const REDACTED_PLACEHOLDER: &str = "[REDACTED_SECRET]";
const MIN_SECRET_LEN: usize = 4;

/// Scrubs known secret strings (and their RFC 3986 percent-encoded forms) from
/// logs, errors, and tool output in a single longest-first pass.
#[derive(Clone, Default)]
pub struct SecretRedactor {
    patterns: Vec<String>,
}

impl fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("pattern_count", &self.patterns.len())
            .finish()
    }
}

impl SecretRedactor {
    /// Builds a redactor from raw secrets, ignoring any value whose trimmed length
    /// is fewer than 4 bytes and adding uppercase RFC 3986 percent-encoded variants.
    pub fn new(secrets: impl IntoIterator<Item = String>) -> Self {
        let mut patterns = Vec::new();
        for raw in secrets {
            let trimmed = raw.trim();
            if trimmed.len() < MIN_SECRET_LEN {
                continue;
            }
            patterns.push(trimmed.to_string());
            let encoded = percent_encode_component(trimmed);
            if encoded != trimmed {
                patterns.push(encoded);
            }
        }
        patterns.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        patterns.dedup();
        Self { patterns }
    }

    /// Replaces every matched secret occurrence with `"[REDACTED_SECRET]"` in a
    /// single longest-first pass so placeholders cannot be recursively corrupted.
    pub fn redact(&self, input: &str) -> String {
        if self.patterns.is_empty() || input.is_empty() {
            return input.to_string();
        }

        let mut out = String::with_capacity(input.len());
        let mut idx = 0;
        while idx < input.len() {
            let rest = &input[idx..];
            if let Some(matched) = self.patterns.iter().find(|pat| rest.starts_with(pat.as_str())) {
                out.push_str(REDACTED_PLACEHOLDER);
                idx += matched.len();
            } else {
                let ch = rest.chars().next().expect("idx < input.len()");
                out.push(ch);
                idx += ch.len_utf8();
            }
        }
        out
    }
}

fn percent_encode_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}
