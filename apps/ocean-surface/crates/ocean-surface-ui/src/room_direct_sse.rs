//! Bounded incremental SSE decoding for the native direct Room stream.
const MAX_BUFFER: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Decoder {
    bytes: Vec<u8>,
}

impl Decoder {
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<(String, String)>, ()> {
        if self
            .bytes
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > MAX_BUFFER)
        {
            return Err(());
        }
        self.bytes.extend_from_slice(chunk);
        let mut events = Vec::new();
        loop {
            let delimiter = [
                self.bytes
                    .windows(2)
                    .position(|v| v == b"\n\n")
                    .map(|i| (i, 2)),
                self.bytes
                    .windows(4)
                    .position(|v| v == b"\r\n\r\n")
                    .map(|i| (i, 4)),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|(offset, _)| *offset);
            let Some((end, len)) = delimiter else { break };
            let frame = std::str::from_utf8(&self.bytes[..end]).map_err(|_| ())?;
            let mut event = "message";
            let mut data = Vec::new();
            for line in frame.split('\n').map(|line| line.trim_end_matches('\r')) {
                if let Some(value) = line.strip_prefix("event:") {
                    event = value.strip_prefix(' ').unwrap_or(value);
                }
                if let Some(value) = line.strip_prefix("data:") {
                    data.push(value.strip_prefix(' ').unwrap_or(value));
                }
            }
            if !data.is_empty() {
                events.push((event.to_string(), data.join("\n")));
            }
            self.bytes.drain(..end + len);
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_utf8_and_multiple_frames_are_preserved() {
        let mut d = Decoder::default();
        let wire = "event: room_message\r\ndata: café\r\n\r\nevent: room_message\ndata: two\n\n"
            .as_bytes();
        let split = wire.iter().position(|b| *b == 0xc3).unwrap() + 1;
        assert!(d.push(&wire[..split]).unwrap().is_empty());
        assert_eq!(
            d.push(&wire[split..]).unwrap(),
            vec![
                ("room_message".into(), "café".into()),
                ("room_message".into(), "two".into())
            ]
        );
    }
    #[test]
    fn oversized_or_invalid_utf8_fails_closed() {
        assert!(Decoder::default()
            .push(&vec![b'x'; MAX_BUFFER + 1])
            .is_err());
        assert!(Decoder::default().push(b"data: \xff\n\n").is_err());
    }
}
