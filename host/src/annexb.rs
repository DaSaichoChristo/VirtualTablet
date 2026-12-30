//! Incremental Annex B H.264 parsing and access-unit grouping.
//!
//! FFmpeg with `-aud 1` emits an Access Unit Delimiter (NAL type 9) at the start
//! of every access unit. We use that delimiter to split the raw H.264 stdout
//! stream into independently timestamped frames without parsing slice headers.

use std::io::{self, Read};

const START_PATTERN: [u8; 3] = [0x00, 0x00, 0x01];

pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1f)
}

fn find_start(buf: &[u8]) -> Option<usize> {
    buf.windows(3).position(|w| w == START_PATTERN)
}

fn trim_trailing_zeros(nal: &mut Vec<u8>) {
    while nal.last() == Some(&0) {
        nal.pop();
    }
}

/// Pulls NAL units (without Annex B start codes) from an arbitrary byte reader.
pub struct AnnexBReader<R: Read> {
    inner: R,
    buf: Vec<u8>,
    eof: bool,
}

impl<R: Read> AnnexBReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            eof: false,
        }
    }

    fn fill(&mut self) -> io::Result<usize> {
        let mut chunk = [0u8; 64 * 1024];
        let n = self.inner.read(&mut chunk)?;
        if n == 0 {
            self.eof = true;
        } else {
            self.buf.extend_from_slice(&chunk[..n]);
        }
        Ok(n)
    }

    /// Next NAL unit without its start code, or `None` at end of stream.
    pub fn next_nal(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let Some(first) = find_start(&self.buf) else {
                if self.eof {
                    self.buf.clear();
                    return Ok(None);
                }
                self.fill()?;
                continue;
            };
            if first > 0 {
                // Discard bytes before the first start code (leading zero bytes
                // or garbage between streams).
                self.buf.drain(..first);
            }

            if let Some(relative) = find_start(&self.buf[3..]) {
                let nal_end = 3 + relative;
                let mut nal = self.buf[3..nal_end].to_vec();
                trim_trailing_zeros(&mut nal);
                self.buf.drain(..nal_end);
                if !nal.is_empty() {
                    return Ok(Some(nal));
                }
                continue; // adjacent start codes
            }

            if self.eof {
                let mut nal = self.buf[3..].to_vec();
                trim_trailing_zeros(&mut nal);
                self.buf.clear();
                if nal.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(nal));
            }

            self.fill()?;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    /// NAL units in decode order, without start codes.
    pub nals: Vec<Vec<u8>>,
    /// True if the access unit contains an IDR slice (NAL type 5).
    pub keyframe: bool,
}

impl AccessUnit {
    fn new(nals: Vec<Vec<u8>>) -> Self {
        let keyframe = nals.iter().any(|nal| nal_type(nal) == Some(5));
        Self { nals, keyframe }
    }

    /// Parameter set NALs (SPS type 7, PPS type 8) carried in this access unit.
    pub fn parameter_sets(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.nals
            .iter()
            .filter(|nal| matches!(nal_type(nal), Some(7) | Some(8)))
    }
}

/// Parse a bounded Annex B buffer (e.g. one MPEG-TS PES payload) into one or
/// more access units. Unlike `AccessUnitReader`, the end of the buffer
/// terminates the final NAL and final access unit immediately, so no
/// next-frame lookahead is required.
pub fn parse_access_units(bytes: &[u8]) -> io::Result<Vec<AccessUnit>> {
    let mut reader = AnnexBReader::new(bytes);
    let mut units = Vec::new();
    let mut current: Vec<Vec<u8>> = Vec::new();
    while let Some(nal) = reader.next_nal()? {
        if nal_type(&nal) == Some(9) && !current.is_empty() {
            units.push(AccessUnit::new(std::mem::take(&mut current)));
        }
        current.push(nal);
    }
    if !current.is_empty() {
        units.push(AccessUnit::new(current));
    }
    Ok(units)
}

/// Groups NAL units into access units using the AUD NAL (type 9) as delimiter.
pub struct AccessUnitReader<R: Read> {
    reader: AnnexBReader<R>,
    pending: Option<Vec<u8>>,
    done: bool,
}

impl<R: Read> AccessUnitReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            reader: AnnexBReader::new(inner),
            pending: None,
            done: false,
        }
    }

    pub fn next_access_unit(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.done {
            return Ok(None);
        }
        let mut current: Vec<Vec<u8>> = Vec::new();
        loop {
            let next = match self.pending.take() {
                Some(nal) => Some(nal),
                None => self.reader.next_nal()?,
            };
            match next {
                None => {
                    self.done = true;
                    if current.is_empty() {
                        return Ok(None);
                    }
                    return Ok(Some(AccessUnit::new(current)));
                }
                Some(nal) => {
                    if nal_type(&nal) == Some(9) && !current.is_empty() {
                        self.pending = Some(nal);
                        return Ok(Some(AccessUnit::new(current)));
                    }
                    current.push(nal);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const SC4: [u8; 4] = [0, 0, 0, 1];
    const SC3: [u8; 3] = [0, 0, 1];

    struct Chunked<R> {
        inner: R,
        max: usize,
    }

    impl<R: Read> Read for Chunked<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let limit = buf.len().min(self.max);
            self.inner.read(&mut buf[..limit])
        }
    }

    fn stream_of(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&SC4);
            out.extend_from_slice(nal);
        }
        out
    }

    #[test]
    fn reads_nals_across_tiny_chunks() {
        let nals: [&[u8]; 3] = [
            &[0x09, 0xf0],
            &[0x67, 0x42, 0x00, 0x1f],
            &[0x68, 0xce, 0x3c, 0x80],
        ];
        let data = stream_of(&nals);
        let mut reader = AnnexBReader::new(Chunked {
            inner: Cursor::new(data),
            max: 2,
        });
        assert_eq!(
            reader.next_nal().unwrap().as_deref(),
            Some(&[0x09, 0xf0][..])
        );
        assert_eq!(
            reader.next_nal().unwrap().as_deref(),
            Some(&[0x67, 0x42, 0x00, 0x1f][..])
        );
        assert_eq!(
            reader.next_nal().unwrap().as_deref(),
            Some(&[0x68, 0xce, 0x3c, 0x80][..])
        );
        assert_eq!(reader.next_nal().unwrap(), None);
        assert_eq!(reader.next_nal().unwrap(), None);
    }

    #[test]
    fn handles_three_byte_start_codes_and_trailing_zeros() {
        let mut data = Vec::new();
        data.extend_from_slice(&SC3);
        data.extend_from_slice(&[0x67, 0x42, 0x11]);
        data.extend_from_slice(&[0, 0, 0]); // trailing_zero_8bits before next start code
        data.extend_from_slice(&SC4);
        data.extend_from_slice(&[0x68, 0xce]);
        data.extend_from_slice(&[0, 0]); // trailing zeros at EOF
        let mut reader = AnnexBReader::new(Cursor::new(data));
        assert_eq!(reader.next_nal().unwrap().unwrap(), vec![0x67, 0x42, 0x11]);
        assert_eq!(reader.next_nal().unwrap().unwrap(), vec![0x68, 0xce]);
        assert_eq!(reader.next_nal().unwrap(), None);
    }

    #[test]
    fn skips_garbage_before_first_start_code() {
        let mut data = vec![0xde, 0xad, 0xbe, 0xef, 0x00, 0x00];
        data.extend_from_slice(&SC4);
        data.extend_from_slice(&[0x09, 0xf0]);
        let mut reader = AnnexBReader::new(Cursor::new(data));
        assert_eq!(reader.next_nal().unwrap().unwrap(), vec![0x09, 0xf0]);
        assert_eq!(reader.next_nal().unwrap(), None);
    }

    #[test]
    fn groups_access_units_by_aud() {
        let data = stream_of(&[
            &[0x09, 0xf0],                   // AUD
            &[0x67, 0x42, 0x00, 0x1f],       // SPS
            &[0x68, 0xce, 0x3c, 0x80],       // PPS
            &[0x65, 0x88, 0x84, 0x21, 0xa0], // IDR slice
            &[0x09, 0x30],                   // AUD
            &[0x41, 0x9a, 0x22, 0x11],       // non-IDR slice
            &[0x09, 0x30],                   // AUD
            &[0x41, 0x9a, 0x22, 0x33],       // non-IDR slice
        ]);
        let mut reader = AccessUnitReader::new(Chunked {
            inner: Cursor::new(data),
            max: 5,
        });

        let first = reader.next_access_unit().unwrap().unwrap();
        assert!(first.keyframe);
        assert_eq!(first.nals.len(), 4);
        assert_eq!(first.parameter_sets().count(), 2);

        let second = reader.next_access_unit().unwrap().unwrap();
        assert!(!second.keyframe);
        assert_eq!(second.nals.len(), 2);
        assert_eq!(second.nals[0][0], 0x09);

        let third = reader.next_access_unit().unwrap().unwrap();
        assert!(!third.keyframe);
        assert_eq!(third.nals.len(), 2);

        assert_eq!(reader.next_access_unit().unwrap(), None);
    }

    #[test]
    fn empty_input_yields_no_access_units() {
        let mut reader = AccessUnitReader::new(Cursor::new(Vec::<u8>::new()));
        assert_eq!(reader.next_access_unit().unwrap(), None);
    }

    #[test]
    fn bounded_buffer_parses_final_access_unit_without_next_aud() {
        let data = stream_of(&[
            &[0x09, 0xf0],
            &[0x67, 0x42, 0x00, 0x1f],
            &[0x68, 0xce, 0x3c, 0x80],
            &[0x65, 0x88, 0x84, 0x21, 0xa0],
        ]);
        let units = parse_access_units(&data).unwrap();
        assert_eq!(units.len(), 1);
        assert!(units[0].keyframe);
        assert_eq!(units[0].nals.len(), 4);
        assert_eq!(units[0].parameter_sets().count(), 2);
    }

    #[test]
    fn nal_type_uses_low_five_bits() {
        assert_eq!(nal_type(&[0x65]), Some(5));
        assert_eq!(nal_type(&[0x67]), Some(7));
        assert_eq!(nal_type(&[]), None);
    }
}
