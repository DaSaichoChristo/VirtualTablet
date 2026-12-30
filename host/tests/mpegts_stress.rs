//! Device-free long-run MPEG-TS demux regression stress.
//!
//! Builds a 600 s / 60 fps synthetic H.264 stream with the same FFmpeg-style
//! packetization as production (explicit PES lengths for normal frames,
//! length-0 PES for >64 KiB keyframes, padded final TS packets, random
//! PAT/PMT re-emission, PCR-only/payload PCR discontinuity packets, CBR null
//! packets, and multiple large-frame boundary shapes). It pushes every AU
//! through the real `MpegTsReader` + `parse_access_units` path and models the
//! Android loopback client: any missing, truncated, malformed, or non-keyframe
//! where a keyframe was expected is counted as a drop-to-keyframe event.
//! Asserts zero drop-to-keyframe events.

use std::io::{self, Read};
use vt_host::annexb::parse_access_units;
use vt_host::mpegts::MpegTsReader;

const WIDTH: usize = 1920;
const HEIGHT: usize = 1200;
const FPS: u64 = 60;
const DURATION_S: usize = 600;
const FRAMES: usize = DURATION_S * FPS as usize;

struct ChunkedReader {
    data: Vec<u8>,
    pos: usize,
    max_chunk: usize,
}

impl Read for ChunkedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = buf
            .len()
            .min(self.max_chunk)
            .min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn pattern_bytes(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2654435761) | 1;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        // Avoid 0x00 so the slice data can never contain an Annex B start
        // code (emulation prevention is not needed).
        out.push((x % 0xdf) as u8 + 0x20);
    }
    out
}

fn make_frame(index: usize, large: bool) -> Vec<u8> {
    let keyframe = index.is_multiple_of(FPS as usize);
    let slice_len = if large {
        66_000 + (index % 11) * 37
    } else {
        600 + (index * 131) % 1_800
    };
    let mut frame = Vec::with_capacity(slice_len + 64);
    // AUD (NAL type 9)
    frame.extend_from_slice(&[0, 0, 0, 1, 0x09, 0xf0]);
    if keyframe {
        // SPS (7) + PPS (8) with synthetic, start-code-free bodies.
        frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0xda]);
        frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
    }
    let header = if keyframe { 0x65 } else { 0x41 };
    frame.extend_from_slice(&[0, 0, 0, 1, header]);
    frame.extend_from_slice(&pattern_bytes(index as u32 + 7, slice_len));
    frame
}

fn ts_header(pid: u16, pusi: bool, cc: u8) -> [u8; 4] {
    [
        0x47,
        (if pusi { 0x40 } else { 0 }) | (((pid >> 8) as u8) & 0x1f),
        pid as u8,
        0x10 | (cc & 0x0f),
    ]
}

fn push_ts(out: &mut Vec<u8>, packet: &[u8]) {
    assert_eq!(packet.len(), 188);
    out.extend_from_slice(packet);
}

fn make_pes(frame: &[u8], force_length_zero: bool) -> Vec<u8> {
    let header_len = 5usize;
    let pes_len = 3 + header_len + frame.len();
    let mut pes = Vec::with_capacity(frame.len() + 14);
    pes.extend_from_slice(&[0, 0, 1, 0xe0]);
    if force_length_zero || pes_len > 0xffff {
        pes.extend_from_slice(&[0, 0]);
    } else {
        pes.extend_from_slice(&(pes_len as u16).to_be_bytes());
    }
    pes.extend_from_slice(&[0x80, 0x00, header_len as u8]);
    // PTS 0/1 marker bytes (dummy valid encoding).
    pes.extend_from_slice(&[0x21, 0, 1, 0, 1]);
    pes.extend_from_slice(frame);
    pes
}

struct TsWriter {
    cc: u8,
    pat_cc: u8,
    pmt_cc: u8,
    pat: Vec<u8>,
    pmt: Vec<u8>,
}

impl TsWriter {
    fn new(video_pid: u16, pmt_pid: u16) -> Self {
        let mut pat = vec![0u8; 188];
        pat[0] = 0x47;
        pat[1] = 0x40;
        pat[2] = 0x00;
        pat[3] = 0x10;
        pat[4] = 0x00; // pointer
        pat[5] = 0x00; // PAT tid
        pat[6] = 0xb0;
        pat[7] = 0x0d;
        pat[8] = 0x00;
        pat[9] = 0x01;
        pat[10] = 0xc1;
        pat[11] = 0x00;
        pat[12] = 0x00;
        pat[13] = 0x00;
        pat[14] = 0x01;
        pat[15] = 0xe0 | ((pmt_pid >> 8) as u8);
        pat[16] = pmt_pid as u8;
        for b in &mut pat[17..] {
            *b = 0xff;
        }
        let mut pmt = vec![0u8; 188];
        pmt[0] = 0x47;
        pmt[1] = 0x40 | ((pmt_pid >> 8) as u8 & 0x1f);
        pmt[2] = pmt_pid as u8;
        pmt[3] = 0x10;
        pmt[4] = 0x00;
        pmt[5] = 0x02; // PMT tid
        pmt[6] = 0xb0;
        pmt[7] = 0x12;
        pmt[8] = 0x00;
        pmt[9] = 0x01;
        pmt[10] = 0xc1;
        pmt[11] = 0x00;
        pmt[12] = 0x00;
        pmt[13] = 0xe0 | ((video_pid >> 8) as u8);
        pmt[14] = video_pid as u8;
        pmt[15] = 0xf0;
        pmt[16] = 0x00;
        pmt[17] = 0x1b; // H.264
        pmt[18] = 0xe0 | ((video_pid >> 8) as u8);
        pmt[19] = video_pid as u8;
        pmt[20] = 0xf0;
        pmt[21] = 0x00;
        for b in &mut pmt[22..] {
            *b = 0xff;
        }
        Self {
            cc: 0,
            pat_cc: 0,
            pmt_cc: 0,
            pat,
            pmt,
        }
    }

    fn push_tables(&mut self, out: &mut Vec<u8>) {
        self.pat[3] = 0x10 | self.pat_cc;
        self.pat_cc = (self.pat_cc + 1) & 0xf;
        push_ts(out, &self.pat);
        self.pmt[3] = 0x10 | self.pmt_cc;
        self.pmt_cc = (self.pmt_cc + 1) & 0xf;
        push_ts(out, &self.pmt);
    }

    fn push_null(&mut self, out: &mut Vec<u8>) {
        let mut p = [0xffu8; 188];
        p[0] = 0x47;
        p[1] = 0x1f;
        p[2] = 0xff;
        p[3] = 0x10;
        push_ts(out, &p);
    }

    fn push_pcr_only(&mut self, out: &mut Vec<u8>, pid: u16, discontinuity: bool) {
        let mut p = [0xffu8; 188];
        p[0] = 0x47;
        p[1] = ((pid >> 8) as u8) & 0x1f;
        p[2] = pid as u8;
        p[3] = 0x20; // adaptation only, CC does not increment
        p[4] = 183;
        p[5] = if discontinuity { 0x90 } else { 0x10 };
        push_ts(out, &p);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_pes(
        &mut self,
        out: &mut Vec<u8>,
        pid: u16,
        pes: &[u8],
        keyframe: bool,
        pcr_start: bool,
        mut mid_padding_index: Option<usize>,
        mid_pcr_index: Option<usize>,
    ) {
        let mut offset = 0usize;
        let mut index = 0usize;
        while offset < pes.len() {
            let first = index == 0;
            let mut p = [0xffu8; 188];
            let mut flags = 0u8;
            let mut extra = 0usize;
            if first && keyframe {
                flags |= 0x40;
            }
            if first && pcr_start {
                flags |= 0x10;
                extra = 6;
            }
            let mid_pcr = mid_pcr_index == Some(index);
            if mid_pcr {
                flags |= 0x10;
                extra = 6;
            }
            let header_bytes = if flags != 0 { 5 + 1 + extra } else { 4 };
            let mut capacity = 188 - header_bytes;
            let forced_padding = mid_padding_index == Some(index);
            if forced_padding {
                capacity = 40;
                mid_padding_index = None;
            }
            let n = (pes.len() - offset).min(capacity);
            let mut payload_start = 4;
            if flags != 0 || n < 184 {
                // ffmpeg style: adaptation field + payload
                let adaptation_len = 183 - n;
                p[3] = 0x30;
                p[4] = adaptation_len as u8;
                if adaptation_len > 0 {
                    p[5] = flags;
                    // PCR bytes at 6..12 are arbitrary marker bytes
                    for b in &mut p[6..6 + extra] {
                        *b = 0x55;
                    }
                }
                payload_start = 188 - n;
            }
            let hdr = ts_header(pid, first, self.cc);
            self.cc = (self.cc + 1) & 0xf;
            p[0] = hdr[0];
            p[1] = hdr[1];
            p[2] = hdr[2];
            if flags == 0 && n == 184 {
                p[3] = 0x10 | (self.cc.wrapping_sub(1) & 0x0f);
            } else {
                p[3] = (p[3] & 0xf0) | (self.cc.wrapping_sub(1) & 0x0f);
            }
            p[payload_start..188].copy_from_slice(&pes[offset..offset + n]);
            push_ts(out, &p);
            offset += n;
            index += 1;
        }
    }
}

#[test]
fn long_run_demux_stress_has_zero_client_drop_to_keyframe_events() {
    let video_pid = 0x100u16;
    let pmt_pid = 0x1000u16;
    let mut writer = TsWriter::new(video_pid, pmt_pid);
    let mut stream = Vec::new();
    let mut expected_frames: Vec<Vec<u8>> = Vec::with_capacity(FRAMES);
    let mut expected_keyframes = Vec::with_capacity(FRAMES);

    // A few null packets mark CBR-style muxers where mid-PES padding is legal.
    writer.push_null(&mut stream);
    writer.push_tables(&mut stream);

    for index in 0..FRAMES {
        let keyframe = index.is_multiple_of(FPS as usize);
        // Make every 10th keyframe a >64 KiB frame, including the first few
        // with adversarial mid-PES padding / PCR insertion placement.
        let large = keyframe && index % (FPS as usize * 10) == 0;
        let frame = make_frame(index, large);
        let pes = make_pes(&frame, false);
        if keyframe {
            // PAT/PMT are re-emitted before keyframes by FFmpeg.
            writer.push_tables(&mut stream);
        }
        if index % (FPS as usize * 2) == 0 {
            writer.push_pcr_only(&mut stream, video_pid, index % 600 == 0);
        }
        if large && index < 10_000 {
            // Force mid-PES adaptation padding after the 65535-byte threshold
            // (old demuxer terminated early and truncated the keyframe).
            let pes_packets = pes.len() / 184;
            let pad_at = (pes_packets * 95 / 100).max(1);
            let pcr_at = Some((pes_packets * 70 / 100).max(2));
            writer.push_pes(
                &mut stream,
                video_pid,
                &pes,
                keyframe,
                true,
                Some(pad_at),
                pcr_at,
            );
        } else if index % 7 == 0 {
            // Periodic PCR payload adaptation in ordinary frames.
            let pes_packets = pes.len() / 184;
            writer.push_pes(
                &mut stream,
                video_pid,
                &pes,
                keyframe,
                index % (FPS as usize) == 0,
                None,
                Some((pes_packets / 2).max(1)),
            );
        } else {
            writer.push_pes(
                &mut stream,
                video_pid,
                &pes,
                keyframe,
                index % (FPS as usize * 2) == 0,
                None,
                None,
            );
        }
        expected_frames.push(frame);
        expected_keyframes.push(keyframe);
        if index % (FPS as usize) == 0 {
            writer.push_null(&mut stream);
        }
    }

    let reader = ChunkedReader {
        data: stream,
        pos: 0,
        max_chunk: 188 * 3,
    };
    let mut demux = MpegTsReader::new(reader);
    let mut received = 0usize;
    let mut keyframes = 0usize;
    let mut malformed = 0usize;
    let mut truncated = 0usize;
    let mut client_drop_to_keyframe_events = 0usize;

    while let Some(payload) = demux.next_frame().expect("demux frame") {
        if received >= FRAMES {
            panic!("unexpected extra frame after {FRAMES}");
        }
        let want = &expected_frames[received];
        let want_key = expected_keyframes[received];
        if payload != *want {
            if payload.len() < want.len() && want.starts_with(&payload) {
                truncated += 1;
            } else {
                malformed += 1;
            }
            client_drop_to_keyframe_events += 1;
        }
        match parse_access_units(&payload) {
            Ok(units) if units.len() == 1 => {
                let au = &units[0];
                if au.keyframe != want_key {
                    malformed += 1;
                    client_drop_to_keyframe_events += 1;
                }
                if au.keyframe {
                    keyframes += 1;
                }
            }
            Ok(_) | Err(_) => {
                malformed += 1;
                client_drop_to_keyframe_events += 1;
            }
        }
        received += 1;
    }

    assert_eq!(received, FRAMES, "frame count");
    assert_eq!(keyframes, FRAMES / FPS as usize, "keyframe count");
    assert_eq!(truncated, 0, "truncated AUs");
    assert_eq!(malformed, 0, "malformed AUs");
    assert_eq!(
        client_drop_to_keyframe_events, 0,
        "client drop-to-keyframe events over {DURATION_S}s @ {FPS}fps {WIDTH}x{HEIGHT}"
    );
}

#[test]
fn pcr_final_padding_packet_emits_before_any_later_read() {
    // A length-0 keyframe whose final TS packet carries PCR/discontinuity flags
    // plus stuffing must be emitted as soon as that final packet arrives, with
    // no read past the end of the PES.
    let writer = TsWriter::new(0x100, 0x1000);
    let frame = make_frame(0, true);
    let pes = make_pes(&frame, false);
    let mut stream = Vec::new();
    let pieces = {
        // Packetize with a final PCR+stuffing adaptation packet manually.
        let mut out = Vec::new();
        let mut offset = 0;
        let mut first = true;
        while offset < pes.len() {
            let mut p = [0xffu8; 188];
            let remaining = pes.len() - offset;
            if remaining <= 183 {
                // last packet: flags PCR + stuffing
                let n = remaining;
                p[3] = 0x30;
                p[4] = (183 - n) as u8;
                p[5] = 0x10;
                p[4] = p[4].max(7);
                let payload_start = 188 - n;
                assert!(payload_start >= 12);
                p[0] = 0x47;
                p[1] = (((0x100u16) >> 8) as u8) & 0x1f | if first { 0x40 } else { 0 };
                p[2] = 0x00;
                p[payload_start..].copy_from_slice(&pes[offset..offset + n]);
                out.extend_from_slice(&p);
                break;
            }
            let n = 184usize;
            let mut p = [0u8; 188];
            p[0] = 0x47;
            p[1] = (((0x100u16) >> 8) as u8) & 0x1f | if first { 0x40 } else { 0 };
            p[2] = 0x00;
            p[3] = 0x10;
            p[4..].copy_from_slice(&pes[offset..offset + n]);
            out.extend_from_slice(&p);
            offset += n;
            first = false;
        }
        out
    };
    stream.extend_from_slice(&pieces);
    let _ = writer;

    struct ExactReader {
        data: Vec<u8>,
        pos: usize,
    }
    impl Read for ExactReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                panic!("demuxer read past the complete PES");
            }
            let n = buf.len().min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    let mut reader = MpegTsReader::new(ExactReader {
        data: stream,
        pos: 0,
    });
    assert_eq!(reader.next_frame().unwrap().unwrap(), frame);
}
