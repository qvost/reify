//! Bound encoded metadata before h3 accumulates a complete HEADERS/unknown frame.
#[derive(Default)]
struct Integer {
    value: u64,
    used: u8,
    length: u8,
}
impl Integer {
    fn byte(&mut self, byte: u8) -> Option<u64> {
        if self.used == 0 {
            self.length = 1 << (byte >> 6);
            self.value = u64::from(byte & 0x3f);
        } else {
            self.value = (self.value << 8) | u64::from(byte);
        }
        self.used += 1;
        if self.used != self.length {
            return None;
        }
        self.used = 0;
        Some(self.value)
    }
}

#[derive(Default)]
struct Frames {
    integer: Integer,
    kind: Option<u64>,
    remaining: u64,
    metadata: u64,
}
impl Frames {
    fn data(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        while !bytes.is_empty() {
            if self.remaining != 0 {
                let count = self.remaining.min(bytes.len() as u64) as usize;
                self.remaining -= count as u64;
                bytes = &bytes[count..];
                continue;
            }
            let byte = bytes[0];
            bytes = &bytes[1..];
            let Some(value) = self.integer.byte(byte) else {
                continue;
            };
            if let Some(kind) = self.kind.take() {
                if kind != 0 {
                    if value > 65536 {
                        return Err(());
                    }
                    self.metadata = self.metadata.checked_add(value + 16).ok_or(())?;
                    if self.metadata > 128 * 1024 {
                        return Err(());
                    }
                }
                self.remaining = value;
            } else {
                self.kind = Some(value);
            }
        }
        Ok(())
    }
}

pub(crate) struct Framing {
    stream_type: Option<Integer>,
    kind: Option<u64>,
    frames: Frames,
}
impl Framing {
    pub(crate) fn new(unidirectional: bool) -> Self {
        Self {
            stream_type: unidirectional.then(Integer::default),
            kind: None,
            frames: Frames::default(),
        }
    }
    pub(crate) fn data(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        if let Some(integer) = &mut self.stream_type {
            while let Some((&byte, rest)) = bytes.split_first() {
                bytes = rest;
                if let Some(kind) = integer.byte(byte) {
                    self.kind = Some(kind);
                    self.stream_type = None;
                    break;
                }
            }
            if self.stream_type.is_some() {
                return Ok(());
            }
        }
        if self.kind.is_none_or(|kind| kind == 0) {
            self.frames.data(bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_headers_fail_before_their_payload_arrives() {
        let mut frames = Framing::new(false);
        assert!(frames.data(&[1, 0x80, 1, 0, 1]).is_err()); // HEADERS length 65,537
        let mut control = Framing::new(true);
        assert!(control.data(&[0, 0x21, 0x80, 1, 0, 1]).is_err());
    }
    #[test]
    fn data_is_streamed_without_applying_metadata_budget() {
        let mut frames = Framing::new(false);
        frames.data(&[0, 0x80, 2, 0, 0]).unwrap(); // DATA length 131,072
        for _ in 0..128 {
            frames.data(&[0u8; 1024]).unwrap();
        }
        frames.data(&[1, 2, 0, 0]).unwrap();
        assert_eq!(frames.frames.metadata, 18);
    }
    #[test]
    fn fragmentation_and_many_small_metadata_frames_remain_bounded() {
        let mut frames = Framing::new(false);
        for byte in [1, 64, 2, 0, 0] {
            frames.data(&[byte]).unwrap();
        }
        for _ in 0..8000 {
            frames.data(&[0x21, 0]).unwrap();
        }
        assert!((0..300).any(|_| frames.data(&[0x21, 0]).is_err()));
        Framing::new(true).data(&[2, 1, 255, 255]).unwrap();
    }
}
