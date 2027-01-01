use crate::error::AgentError;

const MAX_SSE_FRAME_BYTES: usize = 16 * 1024 * 1024;
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Incremental UTF-8-safe Server-Sent Events frame parser.
///
/// Accumulates raw bytes until a blank-line delimiter (`\n\n`, `\r\n\r\n`,
/// `\r\n\n`, or `\n\r\n`) before decoding UTF-8 so multi-byte characters split
/// across TCP chunks never corrupt or panic.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    bom_checked: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, AgentError> {
        if !chunk.is_empty() {
            if self.buffer.len().saturating_add(chunk.len()) > MAX_SSE_FRAME_BYTES {
                return Err(AgentError::Decode(
                    "SSE frame exceeded maximum buffer size".into(),
                ));
            }
            self.buffer.extend_from_slice(chunk);
        }

        if !self.bom_checked {
            if self.buffer.len() >= UTF8_BOM.len() {
                self.bom_checked = true;
                if self.buffer.starts_with(UTF8_BOM) {
                    self.buffer.drain(..UTF8_BOM.len());
                }
            } else if !UTF8_BOM.starts_with(&self.buffer) {
                self.bom_checked = true;
            }
        }

        let mut events = Vec::new();
        while let Some((frame_end, delim_len)) = find_frame_delimiter(&self.buffer) {
            let frame_bytes = self.buffer.drain(..frame_end).collect::<Vec<u8>>();
            self.buffer.drain(..delim_len);
            let frame_str = std::str::from_utf8(&frame_bytes)
                .map_err(|err| AgentError::Decode(format!("invalid UTF-8 in SSE frame: {err}")))?;
            if let Some(event) = parse_frame(frame_str) {
                events.push(event);
            }
        }

        Ok(events)
    }

    /// Flushes any trailing non-empty frame remaining at EOF without a final blank line.
    pub fn finish(&mut self) -> Result<Option<SseEvent>, AgentError> {
        if !self.bom_checked && self.buffer.starts_with(UTF8_BOM) {
            self.buffer.drain(..UTF8_BOM.len());
        }
        self.bom_checked = true;

        if self.buffer.is_empty() {
            return Ok(None);
        }

        let remaining = std::mem::take(&mut self.buffer);
        let frame_str = std::str::from_utf8(&remaining).map_err(|err| {
            AgentError::Decode(format!("invalid UTF-8 in trailing SSE frame: {err}"))
        })?;
        Ok(parse_frame(frame_str))
    }
}

fn find_frame_delimiter(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        match buf[i] {
            b'\n' => {
                if buf.get(i + 1) == Some(&b'\n') {
                    return Some((i, 2));
                }
                if buf.get(i + 1) == Some(&b'\r') && buf.get(i + 2) == Some(&b'\n') {
                    return Some((i, 3));
                }
            }
            b'\r' if buf.get(i + 1) == Some(&b'\n') => {
                if buf.get(i + 2) == Some(&b'\r') && buf.get(i + 3) == Some(&b'\n') {
                    return Some((i, 4));
                }
                if buf.get(i + 2) == Some(&b'\n') {
                    return Some((i, 3));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_frame(frame: &str) -> Option<SseEvent> {
    let mut event: Option<String> = None;
    let mut data_lines = Vec::new();

    for raw_line in frame.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, rest)) => (f, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };
        match field {
            "event" => event = Some(value.to_string()),
            "data" => data_lines.push(value),
            _ => {}
        }
    }

    if data_lines.is_empty() {
        return None;
    }

    Some(SseEvent {
        event,
        data: data_lines.join("\n"),
    })
}
