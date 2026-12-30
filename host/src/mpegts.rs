//! Minimal MPEG-TS demuxer for low-latency FFmpeg stdout framing.
//!
//! Raw Annex B access units delimited only by the next frame's AUD force the
//! host to wait for the next encoded frame before it can emit the current one
//! (a full frame interval at 60 fps). With `-f mpegts -omit_video_pes_length 0`,
//! FFmpeg writes one video PES packet per access unit with an explicit 16-bit
//! PES length, so the whole frame is available as soon as it is encoded.
//!
//! This demuxer assumes the FFmpeg command is single-video-stream and
//! no-B-frame (our encoder setup), which makes each PES payload one access
//! unit. Length-0 PES packets (only possible when a single frame exceeds
//! 65535 bytes) fall back to waiting for the next PES start so we never lose
//! or truncate data.

use anyhow::{bail, Result};
use std::collections::VecDeque;
use std::io::{self, Read};

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;

pub struct MpegTsReader<R: Read> {
    inner: R,
    video_pid: Option<u16>,
    collecting: bool,
    header_parsed: bool,
    payload_offset: usize,
    expected_total: Option<usize>,
    pes_buf: Vec<u8>,
    ready: VecDeque<Vec<u8>>,
    eof: bool,
}

impl<R: Read> MpegTsReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            video_pid: None,
            collecting: false,
            header_parsed: false,
            payload_offset: 0,
            expected_total: None,
            pes_buf: Vec::new(),
            ready: VecDeque::new(),
            eof: false,
        }
    }

    fn reset_pes(&mut self) {
        self.collecting = false;
        self.header_parsed = false;
        self.payload_offset = 0;
        self.expected_total = None;
        self.pes_buf.clear();
    }

    fn finish_current_pes(&mut self) -> Result<()> {
        if !self.collecting {
            return Ok(());
        }
        if !self.header_parsed {
            if !self.pes_buf.is_empty() {
                bail!(
                    "truncated MPEG-TS PES header ({} bytes)",
                    self.pes_buf.len()
                );
            }
            self.reset_pes();
            return Ok(());
        }
        match self.expected_total {
            Some(total) => {
                if self.pes_buf.len() < total {
                    bail!(
                        "truncated MPEG-TS PES packet: got {} of {} bytes",
                        self.pes_buf.len(),
                        total
                    );
                }
                if self.payload_offset <= total {
                    let frame = self.pes_buf[self.payload_offset..total].to_vec();
                    if !frame.is_empty() {
                        self.ready.push_back(frame);
                    }
                }
            }
            None => {
                if self.payload_offset <= self.pes_buf.len() {
                    let frame = self.pes_buf[self.payload_offset..].to_vec();
                    if !frame.is_empty() {
                        self.ready.push_back(frame);
                    }
                }
            }
        }
        self.reset_pes();
        Ok(())
    }

    fn parse_header_and_maybe_finish(&mut self) -> Result<()> {
        if !self.collecting {
            return Ok(());
        }
        if !self.header_parsed {
            if self.pes_buf.len() < 9 {
                return Ok(());
            }
            if self.pes_buf[0..3] != [0x00, 0x00, 0x01] {
                bail!("MPEG-TS PES packet missing start code prefix");
            }
            let stream_id = self.pes_buf[3];
            if !(0xe0..=0xef).contains(&stream_id) {
                bail!("MPEG-TS PES packet is not a video stream (stream_id 0x{stream_id:02x})");
            }
            let pes_len = u16::from_be_bytes([self.pes_buf[4], self.pes_buf[5]]) as usize;
            let header_data_len = self.pes_buf[8] as usize;
            let payload_offset = 9 + header_data_len;
            let expected_total = if pes_len == 0 {
                None
            } else {
                let total = 6 + pes_len;
                if total < payload_offset {
                    bail!(
                        "invalid MPEG-TS PES length {total} smaller than header {payload_offset}"
                    );
                }
                Some(total)
            };
            self.header_parsed = true;
            self.payload_offset = payload_offset;
            self.expected_total = expected_total;
        }
        if let Some(total) = self.expected_total {
            if self.pes_buf.len() >= total {
                if self.payload_offset < total {
                    let frame = self.pes_buf[self.payload_offset..total].to_vec();
                    if !frame.is_empty() {
                        self.ready.push_back(frame);
                    }
                }
                self.reset_pes();
            }
        }
        Ok(())
    }

    fn start_pes(&mut self, payload: &[u8]) -> Result<()> {
        self.reset_pes();
        self.collecting = true;
        self.pes_buf.extend_from_slice(payload);
        self.parse_header_and_maybe_finish()
    }

    fn append_payload(&mut self, payload: &[u8]) -> Result<()> {
        if !self.collecting {
            return Ok(());
        }
        self.pes_buf.extend_from_slice(payload);
        self.parse_header_and_maybe_finish()
    }

    fn process_packet(&mut self, packet: &[u8; TS_PACKET_SIZE]) -> Result<()> {
        if packet[0] != TS_SYNC_BYTE {
            bail!("MPEG-TS sync byte missing (got 0x{:02x})", packet[0]);
        }
        if packet[1] & 0x80 != 0 {
            bail!("MPEG-TS transport error indicator set");
        }
        let pusi = packet[1] & 0x40 != 0;
        let pid = (((packet[1] & 0x1f) as u16) << 8) | packet[2] as u16;
        let adaptation_control = (packet[3] >> 4) & 0x03;
        if adaptation_control == 0 {
            bail!("MPEG-TS packet has reserved adaptation_field_control");
        }
        let mut offset = 4usize;
        let mut stuffing_only_adaptation = false;
        if adaptation_control & 0x02 != 0 {
            let adaptation_len = packet[4] as usize;
            offset = 5 + adaptation_len;
            if offset > TS_PACKET_SIZE {
                bail!("MPEG-TS adaptation field exceeds packet size");
            }
            // The muxer pads the final TS packet of a PES with stuffing-only
            // adaptation (no flags) when the payload does not fill 184 bytes.
            // That marks the end of an otherwise unbounded length-0 PES
            // without waiting for the next frame's PES start.
            stuffing_only_adaptation =
                adaptation_control == 3 && (adaptation_len == 0 || packet[5] == 0);
        }
        if adaptation_control & 0x01 == 0 || offset >= TS_PACKET_SIZE {
            return Ok(());
        }
        let payload = &packet[offset..];
        let is_video_start = pusi
            && payload.len() >= 4
            && payload[0] == 0x00
            && payload[1] == 0x00
            && payload[2] == 0x01
            && (0xe0..=0xef).contains(&payload[3]);

        if is_video_start {
            if self.video_pid.is_none() {
                self.video_pid = Some(pid);
            }
            if self.video_pid != Some(pid) {
                return Ok(());
            }
            if self.collecting {
                // A new PES starts before the previous one had an explicit end:
                // this only happens for a length-0 PES (frame > 65535 bytes).
                // Flush that previous frame now.
                match self.expected_total {
                    Some(_) => bail!("MPEG-TS PES truncated by next PES packet"),
                    None => self.finish_current_pes()?,
                }
            }
            return self.start_pes(payload);
        }
        if self.video_pid != Some(pid) {
            return Ok(());
        }
        self.append_payload(payload)?;
        if stuffing_only_adaptation && self.collecting && self.expected_total.is_none() {
            self.finish_current_pes()?;
        }
        Ok(())
    }

    /// Return the next complete access-unit payload (Annex B bytes), or `None`
    /// at end of stream.
    pub fn next_frame(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(Some(frame));
            }
            if self.eof {
                if self.collecting {
                    let was_unknown = self.header_parsed && self.expected_total.is_none();
                    if was_unknown {
                        if let Err(error) = self.finish_current_pes() {
                            return Err(io::Error::new(io::ErrorKind::InvalidData, error));
                        }
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "MPEG-TS stream ended mid-PES packet",
                    ));
                }
                return Ok(None);
            }
            let mut packet = [0u8; TS_PACKET_SIZE];
            let mut filled = 0usize;
            while filled < TS_PACKET_SIZE {
                let n = self.inner.read(&mut packet[filled..])?;
                if n == 0 {
                    self.eof = true;
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                self.eof = true;
                continue;
            }
            if filled < TS_PACKET_SIZE {
                self.eof = true;
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated MPEG-TS packet ({filled} of {TS_PACKET_SIZE} bytes)"),
                ));
            }
            if let Err(error) = self.process_packet(&packet) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, error));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn ts_packet(pid: u16, pusi: bool, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= 184);
        let mut packet = vec![0xFFu8; TS_PACKET_SIZE];
        packet[0] = TS_SYNC_BYTE;
        packet[1] = (if pusi { 0x40 } else { 0 }) | (((pid >> 8) as u8) & 0x1f);
        packet[2] = pid as u8;
        if payload.len() == 184 {
            packet[3] = 0x10; // payload only
            packet[4..].copy_from_slice(payload);
        } else {
            let adaptation_len = 183 - payload.len();
            packet[3] = 0x30; // adaptation field + payload
            packet[4] = adaptation_len as u8;
            if adaptation_len > 0 {
                packet[5] = 0x00; // adaptation flags
            }
            let payload_start = 188 - payload.len();
            packet[payload_start..].copy_from_slice(payload);
        }
        packet
    }

    fn pes_packet(stream_id: u8, payload: &[u8], with_length: bool) -> Vec<u8> {
        let header_len = 5usize;
        let pes_len = 3 + header_len + payload.len();
        let mut pes = Vec::new();
        pes.extend_from_slice(&[0, 0, 1, stream_id]);
        if with_length && pes_len <= 65535 {
            pes.extend_from_slice(&(pes_len as u16).to_be_bytes());
        } else {
            pes.extend_from_slice(&[0, 0]);
        }
        pes.extend_from_slice(&[0x80, 0x00, header_len as u8]);
        pes.extend_from_slice(&[0x21, 0, 1, 0, 1]); // dummy PTS
        pes.extend_from_slice(payload);
        pes
    }

    fn packetize(pid: u16, pes: &[u8], first_pusi: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        let mut first = true;
        while offset < pes.len() {
            let start = offset;
            let n = (pes.len() - offset).min(184);
            offset += n;
            out.extend_from_slice(&ts_packet(pid, first && first_pusi, &pes[start..start + n]));
            first = false;
        }
        out
    }

    #[test]
    fn emits_explicit_length_pes_without_waiting_for_next_frame() {
        let mut stream = packetize(256, &pes_packet(0xe0, b"frame-one", true), true);
        // Append only the first TS packet of the next frame: the reader must
        // already emit frame one from its explicit PES length.
        let second = pes_packet(0xe0, &[b'x'; 300], true);
        stream.extend_from_slice(&second[..184]);
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"frame-one");
    }

    #[test]
    fn length_zero_pes_flushes_on_next_pes_start() {
        let mut stream = packetize(256, &pes_packet(0xe0, b"frame-one", false), true);
        stream.extend_from_slice(&packetize(256, &pes_packet(0xe0, b"frame-two", true), true));
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"frame-one");
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"frame-two");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn length_zero_pes_emits_immediately_on_stuffing_only_last_packet() {
        // Same as above, but only feed the padded final TS packet of frame one:
        // stuffing-only adaptation marks its end without a next PES start.
        let stream = packetize(256, &pes_packet(0xe0, b"frame-one", false), true);
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"frame-one");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn ignores_non_video_pids_and_handles_split_pes_header() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&ts_packet(4096, true, b"\x00\x02program-map"));
        let pes = pes_packet(0xe0, b"hello", true);
        // Split the PES header across two TS packets using adaptation stuffing.
        let first_payload = &pes[..5];
        stream.extend_from_slice(&ts_packet(256, true, first_payload));
        let rest = &pes[5..];
        let mut offset = 0;
        while offset < rest.len() {
            let n = (rest.len() - offset).min(184);
            stream.extend_from_slice(&ts_packet(256, false, &rest[offset..offset + n]));
            offset += n;
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"hello");
    }
}
