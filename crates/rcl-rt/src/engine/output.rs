//! The `output` events of a try (events.md, section 3). The pieces of the
//! outputs of a process become text without splitting a character, so the
//! pieces of one stream join to the text of its result field.

use crate::clock::Clock;
use crate::event::{Event, Sink, StepInfo, Stream};

/// Turns the pieces of the outputs of one try into events.
pub(super) struct Pieces<'s, 'a> {
    sink: &'s mut dyn Sink,
    clock: &'s dyn Clock,
    step: StepInfo<'a>,
    attempt: u32,
    /// For each stream, the bytes at its end that start a character which
    /// the next piece can complete.
    rest: [Vec<u8>; 2],
}

impl<'s, 'a> Pieces<'s, 'a> {
    pub(super) fn new(
        sink: &'s mut dyn Sink,
        clock: &'s dyn Clock,
        step: StepInfo<'a>,
        attempt: u32,
    ) -> Pieces<'s, 'a> {
        Pieces {
            sink,
            clock,
            step,
            attempt,
            rest: [Vec::new(), Vec::new()],
        }
    }

    /// Takes a piece of a stream and reports the text that is complete.
    pub(super) fn take(&mut self, stream: Stream, bytes: &[u8]) {
        let rest = &mut self.rest[index(stream)];
        rest.extend_from_slice(bytes);
        let cut = rest.len() - incomplete(rest);
        if cut > 0 {
            let text = String::from_utf8_lossy(&rest[..cut]).into_owned();
            rest.drain(..cut);
            self.report(stream, &text);
        }
    }

    /// Reports what is left at the end of the try.
    pub(super) fn finish(mut self) {
        for stream in [Stream::Stdout, Stream::Stderr] {
            let rest = std::mem::take(&mut self.rest[index(stream)]);
            if !rest.is_empty() {
                self.report(stream, &String::from_utf8_lossy(&rest));
            }
        }
    }

    fn report(&mut self, stream: Stream, text: &str) {
        self.sink.event(&Event::Output {
            time: self.clock.now(),
            step: self.step,
            attempt: self.attempt,
            stream,
            text,
        });
    }
}

fn index(stream: Stream) -> usize {
    match stream {
        Stream::Stdout => 0,
        Stream::Stderr => 1,
    }
}

/// The length of the end of `bytes` that starts a UTF-8 sequence and is
/// shorter than it. Cutting before it never splits what a decoder replaces
/// with one U+FFFD, because such a part always starts with a leading byte.
fn incomplete(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xC0 == 0x80 {
            continue;
        }
        let need = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        return if back < need { back } else { 0 };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::incomplete;

    #[test]
    fn the_end_of_a_piece_keeps_a_started_character() {
        let rows: [(&[u8], usize); 8] = [
            (b"", 0),
            (b"abc", 0),
            (b"a\xc3", 1),
            (b"a\xc3\xa9", 0),
            (b"\xe2\x82", 2),
            (b"\xf0\x9f\x98", 3),
            (b"\xf0\x9f\x98\x80", 0),
            (b"a\xff", 0),
        ];
        for (bytes, want) in rows {
            assert_eq!(incomplete(bytes), want, "{bytes:?}");
        }
    }
}
