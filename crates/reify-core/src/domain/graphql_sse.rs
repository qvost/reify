//! Incremental, bounded GraphQL over SSE (`next` / `complete`) decoding.
use crate::ReifyError;
use serde_json::Value;
/// A request-scoped parser. Arbitrary HTTP chunk and UTF-8 boundaries are allowed.
#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    data: String,
    event: String,
    total: usize,
    count: usize,
    complete: bool,
    skip_lf: bool,
}
fn invalid() -> ReifyError {
    ReifyError::ExecutionError("invalid, incomplete or oversized GraphQL SSE stream".into())
}
impl Decoder {
    /// Feed one bounded transport chunk and return complete execution results.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>, ReifyError> {
        self.total = self.total.saturating_add(bytes.len());
        if self.total > 4 * 1024 * 1024 {
            return Err(invalid());
        }
        self.pending.extend_from_slice(bytes);
        let mut messages = Vec::new();
        let mut consumed = 0;
        while consumed < self.pending.len() {
            if self.skip_lf && self.pending[consumed] == b'\n' {
                consumed += 1;
                self.skip_lf = false;
                continue;
            }
            self.skip_lf = false;
            let Some(offset) = self.pending[consumed..]
                .iter()
                .position(|b| matches!(b, b'\n' | b'\r'))
            else {
                break;
            };
            let end = consumed + offset;
            self.skip_lf = self.pending[end] == b'\r';
            let line = std::str::from_utf8(&self.pending[consumed..end]).map_err(|_| invalid())?;
            if line.len() > 64 * 1024 {
                return Err(invalid());
            }
            if line.is_empty() {
                match self.event.as_str() {
                    "next" if !self.complete => {
                        if self.count >= 256 {
                            return Err(invalid());
                        }
                        let value: Value =
                            serde_json::from_str(&self.data).map_err(|_| invalid())?;
                        if !value.is_object()
                            || value.get("data").is_none() && value.get("errors").is_none()
                        {
                            return Err(invalid());
                        }
                        messages.push(value);
                        self.count += 1;
                    }
                    "complete" if !self.complete && self.data.trim().is_empty() => {
                        self.complete = true
                    }
                    "" if self.data.is_empty() => {}
                    _ => return Err(invalid()),
                }
                self.event.clear();
                self.data.clear();
            } else if !line.starts_with(':') {
                let (key, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match key {
                    "event" => self.event = value.into(),
                    "data" => {
                        if self.data.len().saturating_add(value.len() + 1) > 64 * 1024 {
                            return Err(invalid());
                        }
                        self.data.push_str(value);
                        self.data.push('\n');
                    }
                    _ => {}
                }
            }
            consumed = end + 1;
        }
        self.pending.drain(..consumed);
        if self.pending.len() > 64 * 1024 {
            return Err(invalid());
        }
        Ok(messages)
    }
    /// Whether the protocol sent its terminal `complete` event.
    pub fn is_complete(&self) -> bool {
        self.complete
    }
    /// EOF is successful only after an explicit complete event, with no partial event.
    pub fn finish(&self) -> Result<(), ReifyError> {
        if !self.complete
            || !self.pending.is_empty()
            || !self.event.is_empty()
            || !self.data.is_empty()
        {
            Err(invalid())
        } else {
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arbitrary_chunks_multiline_crlf_and_unicode() {
        let bytes=": keepalive\r\nevent: next\r\ndata: {\"data\":\r\ndata: {\"name\":\"café\"}}\r\n\r\nevent: complete\r\n\r\n".as_bytes();
        for size in 1..bytes.len() {
            let mut d = Decoder::default();
            let mut result = Vec::new();
            for chunk in bytes.chunks(size) {
                result.extend(d.push(chunk).unwrap());
            }
            d.finish().unwrap();
            assert_eq!(result[0]["data"]["name"], "café");
        }
    }
    #[test]
    fn bare_carriage_returns_and_empty_complete_data_are_valid() {
        let bytes = b"event: next\rdata: {\"data\":null}\r\revent: complete\rdata: \r\r";
        for size in 1..bytes.len() {
            let mut decoder = Decoder::default();
            let mut messages = Vec::new();
            for chunk in bytes.chunks(size) {
                messages.extend(decoder.push(chunk).unwrap());
            }
            decoder.finish().unwrap();
            assert_eq!(messages.len(), 1);
        }
    }
    #[test]
    fn invalid_incomplete_and_excess_messages_fail_closed() {
        for text in [
            "event: next\ndata: {}\n\n",
            "event: next\ndata: oops\n\n",
            "event: error\ndata: []\n\n",
            "event: complete\n\nevent: next\ndata: {\"data\":null}\n\n",
        ] {
            assert!(Decoder::default().push(text.as_bytes()).is_err());
        }
        let mut d = Decoder::default();
        d.push(b"event: next\ndata: {\"data\":null}\n\n").unwrap();
        assert!(d.finish().is_err());
        for _ in 1..256 {
            d.push(b"event: next\ndata: {\"data\":null}\n\n").unwrap();
        }
        assert!(d.push(b"event: next\ndata: {\"data\":null}\n\n").is_err());
        assert!(Decoder::default().push(&vec![b'x'; 65537]).is_err());
    }
}
