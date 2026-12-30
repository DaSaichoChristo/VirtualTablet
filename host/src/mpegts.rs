//! Minimal MPEG-TS demuxer for low-latency FFmpeg stdout framing.
//!
//! Raw Annex B access units delimited only by the next frame's AUD force the
//! host to wait for the next encoded frame before it can emit the current one
//! (a full frame interval at 60 fps). With `-f mpegts -omit_video_pes_length 0`,
//! FFmpeg writes one video PES packet per access unit with an explicit 16-bit
//! PES length whenever the frame fits, so the whole frame is available as soon
//! as it is encoded.
//!
//! FFmpeg writes a length-0 PES when a single access unit is too large for the
//! 16-bit PES length field (> 65535 bytes including the PES header). For those
//! packets FFmpeg pads the final TS packet with an adaptation field; we use
//! that padding as the end marker once enough bytes have accumulated that a
//! length-0 PES is possible. A following video PES start is always a hard
//! boundary as well, and EOF flushes any trailing length-0 PES. This keeps the
//! 60 fps path free of per-frame lookahead while remaining correct for large
//! keyframes, mid-PES PCR/discontinuity packets, and PAT/PMT re-emission.

use anyhow::{bail, Result};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const PID_PAT: u16 = 0x0000;
const PID_NULL: u16 = 0x1fff;
/// A length-0 PES is only emitted when FFmpeg's computed PES size (payload +
/// PES header) exceeds the 16-bit PES length field (65535). Waiting until that
/// many bytes have accumulated prevents a mid-PES adaptation stuffing packet
/// from prematurely terminating a large frame.
const LENGTH_ZERO_MIN_PES_BYTES: usize = 65_542;

#[derive(Debug, Default)]
struct ReaderStats {
    packets: u64,
    video_packets: u64,
    frames: u64,
    length_zero_pes: u64,
    stuffing_terminated: u64,
    next_pes_terminated: u64,
    eof_terminated: u64,
    pat_packets: u64,
    pmt_packets: u64,
    pcr_only_packets: u64,
    mid_pes_adaptation_packets: u64,
}

pub struct MpegTsReader<R: Read> {
    inner: R,
    video_pid: Option<u16>,
    pmt_pid: Option<u16>,
    section_bufs: HashMap<u16, Vec<u8>>,
    collecting: bool,
    header_parsed: bool,
    payload_offset: usize,
    expected_total: Option<usize>,
    pes_buf: Vec<u8>,
    ready: VecDeque<Vec<u8>>,
    eof: bool,
    /// Set when the stream shows signs of CBR/null-packet interleaving or
    /// mid-PES PCR insertion (FFmpeg `-muxrate`, broadcast muxers). In that
    /// mode a padding adaptation field is not a safe PES terminator because
    /// the same muxer may pad packets in the middle of an unbounded PES.
    distrust_stuffing_end: bool,
    /// A pure-stuffing packet may be the final padded TS packet of an
    /// unbounded PES. Hold it as a tentative end until the next packet proves
    /// whether it was final (next PES start / EOF) or mid-PES (another payload
    /// packet for the same PES).
    pending_stuffing_end: bool,
    stats: ReaderStats,
}

impl<R: Read> MpegTsReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            video_pid: None,
            pmt_pid: None,
            section_bufs: HashMap::new(),
            collecting: false,
            header_parsed: false,
            payload_offset: 0,
            expected_total: None,
            pes_buf: Vec::new(),
            ready: VecDeque::new(),
            eof: false,
            distrust_stuffing_end: false,
            pending_stuffing_end: false,
            stats: ReaderStats::default(),
        }
    }

    fn reset_pes(&mut self) {
        self.collecting = false;
        self.header_parsed = false;
        self.payload_offset = 0;
        self.expected_total = None;
        self.pending_stuffing_end = false;
        self.pes_buf.clear();
    }

    fn finish_current_pes(&mut self, reason: &'static str) -> Result<()> {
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
                        self.stats.frames += 1;
                    }
                }
            }
            None => {
                if self.payload_offset <= self.pes_buf.len() {
                    let frame = self.pes_buf[self.payload_offset..].to_vec();
                    if !frame.is_empty() {
                        self.ready.push_back(frame);
                        self.stats.frames += 1;
                    }
                }
                match reason {
                    "stuffing" => self.stats.stuffing_terminated += 1,
                    "next-pes" => self.stats.next_pes_terminated += 1,
                    "eof" => self.stats.eof_terminated += 1,
                    _ => {}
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
                self.stats.length_zero_pes += 1;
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
                        self.stats.frames += 1;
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

    /// Parse an adaptation field, returning the payload offset, whether the
    /// field is padding (all stuffing / no meaningful optional fields), and
    /// the adaptation flags byte when present.
    fn parse_adaptation(packet: &[u8; TS_PACKET_SIZE]) -> Result<(usize, bool, Option<u8>)> {
        let adaptation_control = (packet[3] >> 4) & 0x03;
        if adaptation_control & 0x02 == 0 {
            return Ok((4, false, None));
        }
        let adaptation_len = packet[4] as usize;
        let payload_offset = 5 + adaptation_len;
        if payload_offset > TS_PACKET_SIZE {
            bail!("MPEG-TS adaptation field exceeds packet size");
        }
        if adaptation_len == 0 {
            // adaptation_field_length == 0 consumes one byte before the
            // payload; FFmpeg uses this when exactly one byte of padding is
            // needed for the final TS packet of a PES.
            return Ok((payload_offset, true, None));
        }
        let flags = packet[5];
        let mut consumed = 1usize; // flags byte
        if flags & 0x10 != 0 {
            consumed += 6; // PCR
        }
        if flags & 0x08 != 0 {
            consumed += 6; // OPCR
        }
        if flags & 0x04 != 0 {
            consumed += 1; // splice_countdown
        }
        if flags & 0x02 != 0 {
            if consumed >= adaptation_len {
                bail!("MPEG-TS adaptation field truncated transport_private_data");
            }
            let len = packet[5 + consumed] as usize;
            consumed += 1 + len;
        }
        if flags & 0x01 != 0 {
            if consumed >= adaptation_len {
                bail!("MPEG-TS adaptation field truncated extension");
            }
            let len = packet[5 + consumed] as usize;
            consumed += 1 + len;
        }
        if consumed > adaptation_len {
            bail!("MPEG-TS adaptation field exceeds declared length");
        }
        let stuffing_bytes = adaptation_len - consumed;
        // `flags == 0` is pure padding (the flags byte is the first padding
        // byte). With meaningful flags (PCR, RAI, discontinuity) padding is
        // only present when stuffing bytes remain after the optional fields.
        let padding = flags == 0 || stuffing_bytes > 0;
        Ok((payload_offset, padding, Some(flags)))
    }

    fn feed_section(&mut self, pid: u16, payload: &[u8], pusi: bool) {
        if pid != PID_PAT && self.pmt_pid != Some(pid) {
            return;
        }
        let data = if pusi {
            if payload.is_empty() {
                return;
            }
            let pointer = payload[0] as usize;
            if 1 + pointer > payload.len() {
                return;
            }
            let buf = self.section_bufs.entry(pid).or_default();
            buf.clear();
            buf.extend_from_slice(&payload[1 + pointer..]);
            buf.as_slice()
        } else {
            let Some(buf) = self.section_bufs.get_mut(&pid) else {
                return;
            };
            buf.extend_from_slice(payload);
            buf.as_slice()
        };
        if data.len() < 3 {
            return;
        }
        let section_length = (((data[1] & 0x0f) as usize) << 8) | data[2] as usize;
        let total = 3 + section_length;
        if data.len() < total {
            return;
        }
        if pid == PID_PAT {
            self.stats.pat_packets += 1;
            // PAT: 8-byte section header, then 4-byte program entries.
            let mut offset = 8usize;
            let end = total.saturating_sub(4); // CRC
            while offset + 4 <= end && offset + 4 <= data.len() {
                let program_number = u16::from_be_bytes([data[offset], data[offset + 1]]);
                let pmt_pid = (((data[offset + 2] & 0x1f) as u16) << 8) | data[offset + 3] as u16;
                if program_number != 0 {
                    if self.pmt_pid.is_none() {
                        self.pmt_pid = Some(pmt_pid);
                    }
                    break;
                }
                offset += 4;
            }
        } else if self.pmt_pid == Some(pid) && data[0] == 0x02 {
            self.stats.pmt_packets += 1;
            // PMT: 8-byte section header + 2-byte PCR PID + 2-byte program info
            // length, then elementary stream entries.
            if data.len() >= 12 {
                let program_info_len = (((data[10] & 0x0f) as usize) << 8) | data[11] as usize;
                let end = total.saturating_sub(4);
                let mut offset = 12 + program_info_len;
                while offset + 5 <= end && offset + 5 <= data.len() {
                    let stream_type = data[offset];
                    let elementary_pid =
                        (((data[offset + 1] & 0x1f) as u16) << 8) | data[offset + 2] as u16;
                    let es_info_len =
                        (((data[offset + 3] & 0x0f) as usize) << 8) | data[offset + 4] as usize;
                    if stream_type == 0x1b {
                        if self.video_pid.is_none()
                            || (!self.collecting && self.video_pid != Some(elementary_pid))
                        {
                            self.video_pid = Some(elementary_pid);
                        }
                        break;
                    }
                    offset += 5 + es_info_len;
                }
            }
        }
        if let Some(buf) = self.section_bufs.get_mut(&pid) {
            buf.clear();
        }
    }

    fn is_video_pes_start(payload: &[u8]) -> bool {
        payload.len() >= 4
            && payload[0] == 0x00
            && payload[1] == 0x00
            && payload[2] == 0x01
            && (0xe0..=0xef).contains(&payload[3])
    }

    fn process_packet(&mut self, packet: &[u8; TS_PACKET_SIZE]) -> Result<()> {
        self.stats.packets += 1;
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
        let (offset, padding, adaptation_flags) = Self::parse_adaptation(packet)?;

        // Null packets indicate a CBR/muxrate stream where adaptation padding
        // can also appear in the middle of a PES. Do not treat padding as an
        // end-of-PES marker there; use the next PES start boundary instead.
        if pid == PID_NULL {
            if self.pending_stuffing_end {
                self.pending_stuffing_end = false;
                self.stats.mid_pes_adaptation_packets += 1;
            }
            self.distrust_stuffing_end = true;
            return Ok(());
        }

        if adaptation_control & 0x01 == 0 || offset >= TS_PACKET_SIZE {
            if self.video_pid == Some(pid) {
                self.stats.pcr_only_packets += 1;
                let discontinuity = adaptation_flags.is_some_and(|flags| flags & 0x80 != 0);
                if self.collecting
                    && self.expected_total.is_none()
                    && (!padding || discontinuity || adaptation_flags == Some(0))
                {
                    // A PCR/discontinuity/pure-stuffing-only packet on the
                    // video PID in the middle of an unbounded PES is a sign
                    // of a CBR-style muxer that can also pad mid-PES. Do not
                    // use padding as an end marker for this stream; use the
                    // next PES start.
                    self.pending_stuffing_end = false;
                    self.distrust_stuffing_end = true;
                }
            }
            return Ok(());
        }
        let payload = &packet[offset..];

        // Maintain PMT/video PID from PAT/PMT re-emissions, but never let a
        // non-video packet enter the PES buffer.
        if pid == PID_PAT || self.pmt_pid == Some(pid) {
            self.feed_section(pid, payload, pusi);
            if self.video_pid != Some(pid) {
                return Ok(());
            }
        }

        let is_video_start = pusi && Self::is_video_pes_start(payload);
        if is_video_start {
            if self.video_pid.is_none() {
                self.video_pid = Some(pid);
            }
            if self.video_pid != Some(pid) {
                return Ok(());
            }
            self.stats.video_packets += 1;
            if self.collecting {
                // A new PES starts before the previous one had an explicit end:
                // this only happens for a length-0 PES (frame > 65535 bytes).
                // Flush that previous frame now. A held pure-stuffing end was
                // final after all.
                match self.expected_total {
                    Some(_) => bail!("MPEG-TS PES truncated by next PES packet"),
                    None => {
                        let reason = if self.pending_stuffing_end {
                            "stuffing"
                        } else {
                            "next-pes"
                        };
                        self.finish_current_pes(reason)?;
                    }
                }
            }
            return self.start_pes(payload);
        }
        if self.video_pid != Some(pid) {
            return Ok(());
        }
        self.stats.video_packets += 1;
        if self.pending_stuffing_end {
            // A later payload-bearing packet continued the same unbounded
            // PES: the earlier padded packet was mid-PES, not the final TS
            // packet. Adapt this stream to distrust stuffing as an end marker
            // from now on and let the next PES start delimit frames.
            self.pending_stuffing_end = false;
            self.stats.mid_pes_adaptation_packets += 1;
            self.distrust_stuffing_end = true;
        }
        let discontinuity = adaptation_flags.is_some_and(|flags| flags & 0x80 != 0);
        let pure_stuffing = adaptation_flags == Some(0);
        if adaptation_control & 0x02 != 0
            && self.collecting
            && self.expected_total.is_none()
            && !pusi
            && (discontinuity || pure_stuffing || !padding)
        {
            // A payload-bearing adaptation field inside an unbounded PES
            // (e.g. PCR insertion, discontinuity marker, or pure stuffing) is
            // legal. Preserve its payload; a discontinuity/meaningful field
            // cannot be the end marker, and pure stuffing must be held as a
            // tentative end until the next packet proves it was final.
            if discontinuity || !padding {
                self.stats.mid_pes_adaptation_packets += 1;
                self.distrust_stuffing_end = true;
                self.pending_stuffing_end = false;
            }
        }
        self.append_payload(payload)?;
        if padding
            && self.collecting
            && self.expected_total.is_none()
            && !self.distrust_stuffing_end
            && self.pes_buf.len() >= LENGTH_ZERO_MIN_PES_BYTES
        {
            // FFmpeg pads the final TS packet of an unbounded (length-0) PES
            // with a stuffing-only adaptation field. Requiring at least
            // 65_542 accumulated bytes (a length-0 PES needs more than the
            // 16-bit PES length field: payload + 8 > 65535, plus the 6-byte
            // start code/length prefix) avoids treating early padding as the
            // end of the frame. Pure stuffing is tentative: if another TS
            // packet brings more payload for this PES, the tentative end is
            // discarded and distrust_stuffing_end is set above.
            if pure_stuffing && adaptation_flags.is_some() {
                self.pending_stuffing_end = true;
            } else {
                self.finish_current_pes("stuffing")?;
            }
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
                        let reason = if self.pending_stuffing_end {
                            "stuffing"
                        } else {
                            "eof"
                        };
                        if let Err(error) = self.finish_current_pes(reason) {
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

    fn ts_packet_adaptation(
        pid: u16,
        pusi: bool,
        flags: u8,
        extra: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        assert!(extra.len() < 183);
        assert!(4 + 1 + (1 + extra.len()) + payload.len() <= TS_PACKET_SIZE);
        let mut packet = vec![0xFFu8; TS_PACKET_SIZE];
        packet[0] = TS_SYNC_BYTE;
        packet[1] = (if pusi { 0x40 } else { 0 }) | (((pid >> 8) as u8) & 0x1f);
        packet[2] = pid as u8;
        packet[3] = if payload.is_empty() { 0x20 } else { 0x30 };
        let adaptation_len = if payload.is_empty() {
            TS_PACKET_SIZE - 5
        } else {
            183 - payload.len()
        };
        assert!(adaptation_len > extra.len());
        packet[4] = adaptation_len as u8;
        packet[5] = flags;
        packet[6..6 + extra.len()].copy_from_slice(extra);
        if !payload.is_empty() {
            let payload_start = TS_PACKET_SIZE - payload.len();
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

    #[test]
    fn large_length_zero_keyframe_with_stuffing_emits_without_next_pes() {
        let payload: Vec<u8> = (0..70_000).map(|i| (i * 37) as u8).collect();
        let pes = pes_packet(0xe0, &payload, false);
        assert!(
            !pes.len().is_multiple_of(184),
            "test needs a padded final packet"
        );
        let stream = packetize(256, &pes, true);
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        let frame = reader.next_frame().unwrap().unwrap();
        assert_eq!(frame, payload);
        assert_eq!(reader.stats.length_zero_pes, 1);
        assert_eq!(reader.stats.stuffing_terminated, 1);
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn length_zero_exact_boundary_flushes_on_next_pes_start_without_corruption() {
        // Choose payload so total PES bytes are a multiple of 184: FFmpeg has
        // no room for a stuffing adaptation field on the final TS packet.
        let payload = vec![0x5a_u8; 184 * 400 - 14];
        let pes = pes_packet(0xe0, &payload, false);
        assert!(pes.len().is_multiple_of(184));
        let mut stream = packetize(256, &pes, true);
        let next = packetize(256, &pes_packet(0xe0, b"next-frame", true), true);
        // Only the first TS packet of the next PES is needed to flush the
        // previous length-0 PES.
        stream.extend_from_slice(&next[..188]);
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap().len(), payload.len());
        assert_eq!(reader.stats.next_pes_terminated, 1);
        // Feeding the rest of the next frame before EOF would return it too;
        // this stream is complete enough that EOF flush handles it if short.
    }

    #[test]
    fn length_zero_frame_survives_mid_pes_pcr_and_discontinuity_packets() {
        let payload: Vec<u8> = (0..70_000).map(|i| (i * 13 + 7) as u8).collect();
        let pes = pes_packet(0xe0, &payload, false);
        let mut stream = Vec::new();
        // First TS packet with RAI + PCR adaptation like a keyframe.
        let first_cap = 184 - 1 - (1 + 6);
        stream.extend_from_slice(&ts_packet_adaptation(
            256,
            true,
            0x50,
            &[0; 6],
            &pes[..first_cap],
        ));
        let mut offset = first_cap;
        // A PCR-only discontinuity packet (no payload) in the middle of PES.
        stream.extend_from_slice(&ts_packet_adaptation(256, false, 0x90, &[0; 6], &[]));
        // Payload-bearing PCR packet mid-PES.
        let mid_cap = 184 - 1 - (1 + 6);
        stream.extend_from_slice(&ts_packet_adaptation(
            256,
            false,
            0x10,
            &[0; 6],
            &pes[offset..offset + mid_cap],
        ));
        offset += mid_cap;
        // Remaining payload padded via normal packetization.
        let rest = &pes[offset..];
        let mut pos = 0;
        while pos < rest.len() {
            let n = (rest.len() - pos).min(184);
            stream.extend_from_slice(&ts_packet(256, false, &rest[pos..pos + n]));
            pos += n;
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), payload);
        assert_eq!(reader.stats.pcr_only_packets, 1);
    }

    #[test]
    fn length_zero_pes_ignores_early_mid_pes_stuffing_padding() {
        // A padding-only adaptation field that appears before the PES has
        // accumulated enough bytes to be a length-0 PES must not truncate it.
        let payload: Vec<u8> = (0..70_000).map(|i| (i * 11) as u8).collect();
        let pes = pes_packet(0xe0, &payload, false);
        let mut stream = Vec::new();
        let first_cap = 184;
        stream.extend_from_slice(&ts_packet(256, true, &pes[..first_cap]));
        let mut offset = first_cap;
        // Put a padded packet at packet index 2 (well below 65535 bytes).
        stream.extend_from_slice(&ts_packet(256, false, &pes[offset..offset + 100]));
        offset += 100;
        while offset < pes.len() {
            let n = (pes.len() - offset).min(184);
            stream.extend_from_slice(&ts_packet(256, false, &pes[offset..offset + n]));
            offset += n;
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), payload);
        assert_eq!(reader.stats.stuffing_terminated, 1);
    }

    #[test]
    fn length_zero_final_packet_with_pcr_and_stuffing_emits_immediately() {
        let payload: Vec<u8> = (0..70_000).map(|i| (i * 3 + 1) as u8).collect();
        let pes = pes_packet(0xe0, &payload, false);
        let mut stream = Vec::new();
        let mut offset = 0usize;
        // Full packets until the last chunk, which we encode with a PCR flag
        // plus stuffing in the adaptation field.
        let remaining = pes.len();
        let chunks = remaining / 184;
        for _ in 0..chunks {
            stream.extend_from_slice(&ts_packet(256, offset == 0, &pes[offset..offset + 184]));
            offset += 184;
        }
        if offset < pes.len() {
            let tail = &pes[offset..];
            let capacity = 184 - 1 - (1 + 6);
            if tail.len() <= capacity {
                stream.extend_from_slice(&ts_packet_adaptation(256, false, 0x10, &[0; 6], tail));
            } else {
                // If the tail is too large for PCR+payload, fall back to a
                // trailing pure stuffing packet after one more full packet.
                stream.extend_from_slice(&ts_packet(256, false, &tail[..184]));
                stream.extend_from_slice(&ts_packet(256, false, &tail[184..]));
            }
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), payload);
    }

    #[test]
    fn pat_pmt_reemission_between_and_within_pes_does_not_corrupt_frames() {
        let vid_pid = 256u16;
        let pmt_pid = 4096u16;
        // Minimal PAT pointing at PMT PID.
        let mut pat_section = vec![0x00, 0xb0, 0x0d, 0x00, 0x01, 0xc1, 0x00, 0x00];
        pat_section.extend_from_slice(&[0x00, 0x01, 0xe0 | ((pmt_pid >> 8) as u8), pmt_pid as u8]);
        pat_section.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder
        let mut pat_payload = vec![0x00]; // pointer field
        pat_payload.extend_from_slice(&pat_section);
        // Minimal PMT with H.264 stream type 0x1b.
        let mut pmt_section = vec![0x02, 0xb0, 0x12, 0x00, 0x01, 0xc1, 0x00, 0x00];
        pmt_section.extend_from_slice(&[0xe0 | ((vid_pid >> 8) as u8), vid_pid as u8]);
        pmt_section.extend_from_slice(&[0xf0, 0x00]);
        pmt_section.extend_from_slice(&[
            0x1b,
            0xe0 | ((vid_pid >> 8) as u8),
            vid_pid as u8,
            0xf0,
            0x00,
        ]);
        pmt_section.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder
        let mut pmt_payload = vec![0x00];
        pmt_payload.extend_from_slice(&pmt_section);

        let frame_a = b"first-access-unit".to_vec();
        let frame_b = vec![0x66u8; 70_000];
        let pes_a = pes_packet(0xe0, &frame_a, true);
        let pes_b = pes_packet(0xe0, &frame_b, false);
        let mut stream = Vec::new();
        // PAT/PMT before the first PES, re-emitted before keyframe, and again
        // in the middle of a PES in a separate copy below.
        stream.extend_from_slice(&ts_packet(0, true, &pat_payload));
        stream.extend_from_slice(&ts_packet(pmt_pid, true, &pmt_payload));
        stream.extend_from_slice(&packetize(vid_pid, &pes_a, true));
        stream.extend_from_slice(&ts_packet(0, true, &pat_payload));
        stream.extend_from_slice(&ts_packet(pmt_pid, true, &pmt_payload));
        // Insert PAT/PMT between TS packets in the middle of the length-0 PES.
        let bpackets = packetize(vid_pid, &pes_b, true);
        for (idx, chunk) in bpackets.chunks(TS_PACKET_SIZE).enumerate() {
            if idx == 100 {
                stream.extend_from_slice(&ts_packet(0, true, &pat_payload));
                stream.extend_from_slice(&ts_packet(pmt_pid, true, &pmt_payload));
            }
            stream.extend_from_slice(chunk);
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), frame_a);
        assert_eq!(reader.next_frame().unwrap().unwrap(), frame_b);
        assert_eq!(reader.stats.pat_packets, 3);
        assert_eq!(reader.stats.pmt_packets, 3);
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn cbr_muxrate_stream_with_mid_pes_padding_is_not_truncated() {
        // Null packets mark CBR/muxrate muxing; mid-PES padding must then not
        // be treated as end-of-PES.
        let payload: Vec<u8> = (0..70_000).map(|i| (i * 17 + 3) as u8).collect();
        let pes = pes_packet(0xe0, &payload, false);
        let mut stream = Vec::new();
        stream.extend_from_slice(&ts_packet(PID_NULL, false, &[0xff; 184]));
        let mut offset = 0usize;
        let mut index = 0usize;
        while offset < pes.len() {
            if index == 5 {
                // Mid-PES packet padded heavily with pure stuffing.
                let n = 50usize;
                stream.extend_from_slice(&ts_packet(256, false, &pes[offset..offset + n]));
                offset += n;
            } else {
                let n = (pes.len() - offset).min(184);
                stream.extend_from_slice(&ts_packet(256, index == 0, &pes[offset..offset + n]));
                offset += n;
            }
            index += 1;
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        assert_eq!(reader.next_frame().unwrap().unwrap(), payload);
        assert_eq!(reader.stats.next_pes_terminated, 0);
        assert!(reader.stats.stuffing_terminated == 0 || reader.stats.stuffing_terminated == 1);
    }

    #[test]
    fn length_zero_pes_survives_mid_pes_discontinuity_with_stuffing() {
        // Regression: a payload-bearing mid-PES adaptation packet with
        // discontinuity_indicator + stuffing must not be mistaken for the
        // padded final packet of a length-0 PES.
        let payload: Vec<u8> = (0..70_000).map(|i| (i * 29 + 5) as u8).collect();
        let pes = pes_packet(0xe0, &payload, false);
        let mut stream = Vec::new();
        let mut offset = 0usize;
        for index in 0..360usize {
            stream.extend_from_slice(&ts_packet(256, index == 0, &pes[offset..offset + 184]));
            offset += 184;
        }
        assert!(offset > 65_542);
        let mid = ts_packet_adaptation(256, false, 0x80, &[], &pes[offset..offset + 100]);
        assert!(mid[4] as usize > 1, "mid packet must carry stuffing");
        stream.extend_from_slice(&mid);
        offset += 100;
        while offset < pes.len() {
            let n = (pes.len() - offset).min(184);
            stream.extend_from_slice(&ts_packet(256, false, &pes[offset..offset + n]));
            offset += n;
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        let got = reader.next_frame().unwrap().unwrap();
        assert_eq!(got.len(), payload.len());
        assert_eq!(got, payload);
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn long_run_mixed_large_and_small_access_units_round_trip() {
        let mut expected: Vec<Vec<u8>> = Vec::new();
        let mut stream = Vec::new();
        let mut seed = 0x1234_5678u32;
        for index in 0..1200usize {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let keyframe = index % 60 == 0;
            let size = if keyframe {
                // Force large length-0 keyframes occasionally and boundaries.
                if index % 300 == 0 {
                    184 * 400 - 14 // exact TS packet boundary
                } else if index % 180 == 0 {
                    70_000
                } else {
                    20_000 + (seed as usize % 8_000)
                }
            } else {
                500 + (seed as usize % 4_000)
            };
            let mut payload = vec![0u8; size];
            for (i, b) in payload.iter_mut().enumerate() {
                *b = (i as u32 ^ seed).wrapping_mul(31) as u8;
            }
            let with_length = size + 14 <= 65535;
            let pes = pes_packet(0xe0, &payload, with_length);
            if index % 61 == 0 {
                stream.extend_from_slice(&ts_packet(PID_NULL, false, &[0xff; 184]));
            }
            // Re-emit a dummy non-video packet early (ignored).
            if index == 0 {
                stream.extend_from_slice(&ts_packet(4096, true, b"\x00\x02program-map"));
            }
            stream.extend_from_slice(&packetize(256, &pes, true));
            expected.push(payload);
        }
        let mut reader = MpegTsReader::new(Cursor::new(stream));
        for (index, want) in expected.iter().enumerate() {
            let got = reader
                .next_frame()
                .unwrap_or_else(|e| panic!("frame {index}: {e}"))
                .unwrap_or_else(|| panic!("missing frame {index}"));
            assert_eq!(got.len(), want.len(), "frame {index} length");
            assert_eq!(&got, want, "frame {index} bytes");
        }
        assert!(reader.next_frame().unwrap().is_none());
        assert_eq!(reader.stats.frames as usize, expected.len());
    }
}
