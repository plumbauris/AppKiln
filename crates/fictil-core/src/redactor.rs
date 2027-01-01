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
        let mut buf = input.to_string();
        self.redact_stream_chunk(&mut buf, "", true)
    }

    /// Incrementally redacts streaming text chunks using a holdback buffer so
    /// secrets split across consecutive chunks are never leaked.
    ///
    /// Pass `flush = false` for intermediate chunks and `flush = true` when the
    /// stream finishes to emit the remaining buffered tail.
    pub fn redact_stream_chunk(&self, buf: &mut String, chunk: &str, flush: bool) -> String {
        if self.patterns.is_empty() {
            if buf.is_empty() {
                return chunk.to_string();
            }
            buf.push_str(chunk);
            return std::mem::take(buf);
        }

        buf.push_str(chunk);
        if buf.is_empty() {
            return String::new();
        }

        let mut out = String::with_capacity(buf.len());
        let mut idx = 0;
        while idx < buf.len() {
            let rest = &buf[idx..];
            if !flush
                && self
                    .patterns
                    .iter()
                    .any(|pat| pat.len() > rest.len() && pat.starts_with(rest))
            {
                break;
            }
            if let Some(matched) = self.patterns.iter().find(|pat| rest.starts_with(pat.as_str())) {
                out.push_str(REDACTED_PLACEHOLDER);
                idx += matched.len();
            } else {
                let ch = rest.chars().next().expect("idx < buf.len()");
                out.push(ch);
                idx += ch.len_utf8();
            }
        }
        buf.drain(..idx);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_stream_chunk_holds_back_split_and_overlapping_secrets_and_utf8() {
        let redactor = SecretRedactor::new([
            "sk-split-secret".to_string(),
            "sk-split-secret-v2".to_string(),
        ]);
        let mut buf = String::new();
        let mut emitted = Vec::new();
        for chunk in ["你好 ", "sk-sp", "lit-secret", "-v2!", " 结束"] {
            let part = redactor.redact_stream_chunk(&mut buf, chunk, false);
            if !part.is_empty() {
                emitted.push(part);
            }
        }
        let tail = redactor.redact_stream_chunk(&mut buf, "", true);
        if !tail.is_empty() {
            emitted.push(tail);
        }
        for piece in &emitted {
            assert!(!piece.contains("sk-sp"));
            assert!(!piece.contains("lit-secret"));
        }
        assert_eq!(emitted.concat(), "你好 [REDACTED_SECRET]! 结束");
    }
}
