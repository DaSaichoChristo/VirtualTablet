//! Adversarial MPEG-TS demuxer edge-case probes (agent3).
//!
//! Each test constructs a crafted TS byte stream (device-free) and asserts the
//! `MpegTsReader` produces exact AU boundaries without truncation or avoidable
//! lookahead. Failing tests document real demuxer defects.

use std::cell::RefCell;
use std::io::{self, Read};
use std::rc::Rc;
use vt_host::mpegts::MpegTsReader;

const TS: usize = 188;
const VIDEO_PID: u16 = 0x0100;
const PMT_PID: u16 = 0x1000;

/// Reader backed by a growable byte queue. When the queue is drained it
/// returns `WouldBlock` rather than EOF, so a test can prove whether the
/// demuxer emitted a frame without reading further.
struct FeedReader {
    data: Rc<RefCell<Vec<u8>>>,
    pos: usize,
}

impl FeedReader {
    fn new(data: Vec<u8>) -> (Self, Rc<RefCell<Vec<u8>>>) {
        let shared = Rc::new(RefCell::new(data));
        (
            Self {
                data: shared.clone(),
                pos: 0,
            },
            shared,
        )
    }
}

impl Read for FeedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let data = self.data.borrow();
        if self.pos >= data.len() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "no more bytes staged",
            ));
        }
        let n = buf.len().min(data.len() - self.pos);
        buf[..n].copy_from_slice(&data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn ts_header(pid: u16, pusi: bool, adaptation_control: u8, cc: u8) -> Vec<u8> {
    vec![
        0x47,
        (if pusi { 0x40 } else { 0 }) | (((pid >> 8) as u8) & 0x1f),
        pid as u8,
        ((adaptation_control & 0x03) << 4) | (cc & 0x0f),
    ]
}

/// Build one TS packet with an adaptation field. `extra` is the optional
/// adaptation-body bytes after the flags byte (e.g. 6 PCR bytes). Remaining
/// adaptation bytes are 0xFF stuffing. `adaptation_len` is derived to fill the
/// 188-byte packet exactly.
fn ts_packet_adapt(
    pid: u16,
    pusi: bool,
    cc: u8,
    flags: u8,
    extra: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    assert!(payload.len() <= 184);
    if payload.len() == 184 {
        assert_eq!(flags, 0);
        assert!(extra.is_empty());
        let mut p = vec![0u8; TS];
        p[..4].copy_from_slice(&ts_header(pid, pusi, 0x01, cc));
        p[4..].copy_from_slice(payload);
        return p;
    }
    let adaptation_len = 183 - payload.len();
    if adaptation_len == 0 {
        // adaptation_field_length == 0: one byte consumed before payload.
        assert_eq!(flags, 0);
        assert!(extra.is_empty());
        let mut p = vec![0xFFu8; TS];
        p[..4].copy_from_slice(&ts_header(pid, pusi, 0x03, cc));
        p[4] = 0;
        p[5..].copy_from_slice(payload);
        return p;
    }
    // 1 flags byte + extra + stuffing must fit in adaptation_len.
    assert!(adaptation_len > extra.len());
    let mut p = vec![0xFFu8; TS];
    p[..4].copy_from_slice(&ts_header(pid, pusi, 0x03, cc));
    p[4] = adaptation_len as u8;
    p[5] = flags;
    p[6..6 + extra.len()].copy_from_slice(extra);
    let payload_start = TS - payload.len();
    p[payload_start..].copy_from_slice(payload);
    p
}

fn ts_packet_payload(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> Vec<u8> {
    assert_eq!(payload.len(), 184);
    ts_packet_adapt(pid, pusi, cc, 0, &[], payload)
}

fn papm_payloads() -> (Vec<u8>, Vec<u8>) {
    let mut pat = vec![0x00, 0x00, 0xb0, 0x0d, 0x00, 0x01, 0xc1, 0x00, 0x00];
    pat.extend_from_slice(&[
        0x00,
        0x01,
        0xe0 | ((PMT_PID >> 8) as u8),
        PMT_PID as u8,
        0,
        0,
        0,
        0, // CRC placeholder
    ]);
    let mut pat_payload = vec![0x00]; // pointer_field
    pat_payload.extend_from_slice(&pat);

    let mut pmt = vec![0x02, 0xb0, 0x12, 0x00, 0x01, 0xc1, 0x00, 0x00];
    pmt.extend_from_slice(&[0xe0 | ((VIDEO_PID >> 8) as u8), VIDEO_PID as u8, 0xf0, 0x00]);
    pmt.extend_from_slice(&[
        0x1b,
        0xe0 | ((VIDEO_PID >> 8) as u8),
        VIDEO_PID as u8,
        0xf0,
        0x00,
    ]);
    pmt.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder
    let mut pmt_payload = vec![0x00]; // pointer_field
    pmt_payload.extend_from_slice(&pmt);
    (pat_payload, pmt_payload)
}

fn push_tables(out: &mut Vec<u8>) {
    let (pat, pmt) = papm_payloads();
    out.extend_from_slice(&ts_packet_adapt(0, true, 0, 0, &[], &pat));
    out.extend_from_slice(&ts_packet_adapt(PMT_PID, true, 0, 0, &[], &pmt));
}

fn push_null(out: &mut Vec<u8>) {
    let mut p = [0xffu8; TS];
    p[0] = 0x47;
    p[1] = 0x1f;
    p[2] = 0xff;
    p[3] = 0x10;
    out.extend_from_slice(&p);
}

fn make_pes(stream_id: u8, payload: &[u8], explicit_length: bool) -> Vec<u8> {
    let header_len = 5usize;
    let pes_len = 3 + header_len + payload.len();
    let mut pes = Vec::with_capacity(payload.len() + 14);
    pes.extend_from_slice(&[0, 0, 1, stream_id]);
    if explicit_length && pes_len <= 0xffff {
        pes.extend_from_slice(&(pes_len as u16).to_be_bytes());
    } else {
        pes.extend_from_slice(&[0, 0]);
    }
    pes.extend_from_slice(&[0x80, 0x00, header_len as u8]);
    pes.extend_from_slice(&[0x21, 0, 1, 0, 1]); // dummy PTS
    pes.extend_from_slice(payload);
    pes
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(37).wrapping_add(seed as usize * 13)) as u8)
        .collect()
}

/// Packetize a full PES into TS packets; all full payload packets first, then
/// a padded final packet when the tail is not 184 bytes.
fn packetize_pes(out: &mut Vec<u8>, pes: &[u8], cc: &mut u8) {
    let mut offset = 0usize;
    let mut first = true;
    while offset < pes.len() {
        let n = (pes.len() - offset).min(184);
        out.extend_from_slice(&ts_packet_adapt(
            VIDEO_PID,
            first,
            *cc,
            0,
            &[],
            &pes[offset..offset + n],
        ));
        *cc = (*cc + 1) & 0x0f;
        offset += n;
        first = false;
    }
}

fn expect_frame(reader: &mut MpegTsReader<impl Read>, label: &str) -> Vec<u8> {
    reader
        .next_frame()
        .unwrap_or_else(|e| panic!("{label}: next_frame failed: {e}"))
        .unwrap_or_else(|| panic!("{label}: next_frame returned None"))
}

// ---------------------------------------------------------------------------
// 1. Explicit-length PES followed immediately by PAT/PMT re-emission.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_keyframe_then_pat_pmt_reemission_explicit() {
    let frame_a = pattern(5_000, 1);
    let frame_b = pattern(700, 2);
    let pes_a = make_pes(0xe0, &frame_a, true);
    let pes_b = make_pes(0xe0, &frame_b, true);

    let mut stream = Vec::new();
    push_tables(&mut stream);
    let mut cc = 0u8;
    packetize_pes(&mut stream, &pes_a, &mut cc);
    // PAT/PMT re-emitted immediately after the keyframe's final TS packet.
    push_tables(&mut stream);
    packetize_pes(&mut stream, &pes_b, &mut cc);

    // First frame must be available without reading the trailing PAT/PMT or
    // the next PES: stage only the keyframe PES.
    let mut staged = Vec::new();
    packetize_pes(&mut staged, &pes_a, &mut 0u8);
    let (reader, _shared) = FeedReader::new(staged);
    let mut early = MpegTsReader::new(reader);
    assert_eq!(expect_frame(&mut early, "explicit early"), frame_a);

    let mut reader = MpegTsReader::new(io::Cursor::new(stream));
    assert_eq!(expect_frame(&mut reader, "explicit frame_a"), frame_a);
    assert_eq!(expect_frame(&mut reader, "explicit frame_b"), frame_b);
    assert!(reader.next_frame().unwrap().is_none());
}

#[test]
fn agent3_mpegts_edges_keyframe_then_pat_pmt_reemission_length_zero_padded() {
    let frame_a = pattern(70_000, 3);
    let frame_b = pattern(900, 4);
    let pes_a = make_pes(0xe0, &frame_a, false);
    assert_eq!(&pes_a[4..6], &[0, 0], "expected length-0 PES");
    let pes_b = make_pes(0xe0, &frame_b, true);

    let mut stream = Vec::new();
    push_tables(&mut stream);
    let mut cc = 0u8;
    packetize_pes(&mut stream, &pes_a, &mut cc);
    push_tables(&mut stream);
    packetize_pes(&mut stream, &pes_b, &mut cc);

    let mut reader = MpegTsReader::new(io::Cursor::new(stream));
    assert_eq!(expect_frame(&mut reader, "l0 frame_a"), frame_a);
    assert_eq!(expect_frame(&mut reader, "l0 frame_b"), frame_b);
    assert!(reader.next_frame().unwrap().is_none());
}

// ---------------------------------------------------------------------------
// 2. Length-0 PES whose final TS packet carries PCR + stuffing.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_length_zero_final_packet_pcr_and_stuffing_immediate() {
    let payload = pattern(70_000, 5);
    let pes = make_pes(0xe0, &payload, false);
    let mut stream = Vec::new();
    let mut cc = 0u8;
    let mut offset = 0usize;
    let mut first = true;
    while offset < pes.len() {
        let remaining = pes.len() - offset;
        if remaining <= 176 {
            // Final packet: PCR flag (0x10) + 6 PCR bytes + stuffing.
            let adaptation_len = 183 - remaining;
            assert!(adaptation_len > 7, "need real stuffing after PCR");
            let mut pkt = ts_packet_adapt(
                VIDEO_PID,
                first,
                cc,
                0x10,
                &[0x55; 6],
                &pes[offset..offset + remaining],
            );
            // Confirm it really has PCR+stuffing as intended.
            assert_eq!(pkt[3] >> 4 & 0x03, 0x03);
            assert_eq!(pkt[4] as usize, adaptation_len);
            assert_eq!(pkt[5] & 0x10, 0x10);
            pkt[0] = 0x47;
            stream.extend_from_slice(&pkt);
            break;
        } else {
            stream.extend_from_slice(&ts_packet_payload(
                VIDEO_PID,
                first,
                cc,
                &pes[offset..offset + 184],
            ));
            cc = (cc + 1) & 0x0f;
            offset += 184;
            first = false;
        }
    }

    let (reader, _shared) = FeedReader::new(stream);
    let mut demux = MpegTsReader::new(reader);
    // Only the frame is staged. If the demuxer needs another read it will see
    // WouldBlock instead of returning the frame.
    let got = demux
        .next_frame()
        .expect("should not need lookahead")
        .expect("frame");
    assert_eq!(got, payload);
}

// ---------------------------------------------------------------------------
// 3. Mid-PES padding packet carrying discontinuity_indicator.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_mid_pes_padding_with_discontinuity_flag_does_not_truncate() {
    let payload = pattern(70_000, 6);
    let pes = make_pes(0xe0, &payload, false);

    // Emit enough full TS packets that >65535 PES bytes have accumulated,
    // then a payload-bearing adaptation packet with discontinuity_indicator
    // (0x80) + stuffing, then the remaining PES bytes and regular final pad.
    let mut stream = Vec::new();
    let mut cc = 0u8;
    let mut offset = 0usize;
    let mut first = true;

    for _ in 0..360 {
        stream.extend_from_slice(&ts_packet_payload(
            VIDEO_PID,
            first,
            cc,
            &pes[offset..offset + 184],
        ));
        cc = (cc + 1) & 0x0f;
        offset += 184;
        first = false;
    }
    assert!(offset > 65_535, "must be past the length-0 threshold");
    // Mid-PES discontinuity packet: flags 0x80, 100 payload bytes, 82 stuffing.
    let mid_payload = &pes[offset..offset + 100];
    let mid = ts_packet_adapt(VIDEO_PID, false, cc, 0x80, &[], mid_payload);
    assert!(mid[4] as usize > 1, "must contain stuffing");
    stream.extend_from_slice(&mid);
    cc = (cc + 1) & 0x0f;
    offset += 100;

    while offset < pes.len() {
        let n = (pes.len() - offset).min(184);
        stream.extend_from_slice(&ts_packet_adapt(
            VIDEO_PID,
            false,
            cc,
            0,
            &[],
            &pes[offset..offset + n],
        ));
        cc = (cc + 1) & 0x0f;
        offset += n;
    }

    let mut demux = MpegTsReader::new(io::Cursor::new(stream));
    let got = demux
        .next_frame()
        .expect("next_frame")
        .expect("frame should be emitted");
    if got != payload {
        eprintln!(
            "truncated/corrupted frame: got {} bytes, expected {} bytes (prefix match={})",
            got.len(),
            payload.len(),
            payload.starts_with(&got)
        );
    }
    assert_eq!(
        got.len(),
        payload.len(),
        "AU truncated at mid-PES discontinuity packet"
    );
    assert_eq!(got, payload, "AU corrupted by mid-PES discontinuity packet");
    assert!(demux.next_frame().unwrap().is_none());
}

// ---------------------------------------------------------------------------
// 4. Exact-fill length-0 PES: correctness and unavoidable lookahead.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_exact_fill_length_zero_pes_boundaries_and_lookahead() {
    // Payload chosen so total PES size (14 + payload) is an exact multiple of
    // 184: the final TS packet has no adaptation padding at all.
    let payload = pattern(184 * 400 - 14, 7);
    let pes = make_pes(0xe0, &payload, false);
    assert_eq!(pes.len() % 184, 0);

    let next_payload = pattern(321, 8);
    let next_pes = make_pes(0xe0, &next_payload, true);

    let mut exact_only = Vec::new();
    packetize_pes(&mut exact_only, &pes, &mut 0u8);
    // Append PAT/PMT re-emission, still no following video PES.
    push_tables(&mut exact_only);

    let (reader, shared) = FeedReader::new(exact_only);
    let mut demux = MpegTsReader::new(reader);
    // The exact-fill length-0 PES has no end marker. The demuxer cannot know
    // it ended until the next PES start (or EOF), so it must have attempted a
    // further read.
    let first_attempt = demux.next_frame();
    match &first_attempt {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            eprintln!("lookahead observed: exact-fill length-0 PES held until next read");
        }
        Ok(Some(frame)) => {
            assert_eq!(
                frame.as_slice(),
                payload.as_slice(),
                "early emission would still need to be complete"
            );
        }
        other => panic!("unexpected first next_frame result: {other:?}"),
    }
    // Feed one TS packet of the next PES: this is the hard boundary that
    // flushes the previous length-0 PES.
    {
        let mut next_packets = Vec::new();
        packetize_pes(&mut next_packets, &next_pes, &mut 0u8);
        shared.borrow_mut().extend_from_slice(&next_packets[..TS]);
    }
    let got = expect_frame(&mut demux, "exact-fill after next PES start");
    assert_eq!(got.len(), payload.len());
    assert_eq!(got, payload);
    // Feed the rest of the next PES and check it too.
    {
        let mut next_packets = Vec::new();
        packetize_pes(&mut next_packets, &next_pes, &mut 0u8);
        shared.borrow_mut().extend_from_slice(&next_packets[TS..]);
    }
    assert_eq!(expect_frame(&mut demux, "following frame"), next_payload);
    // At this point the reader queue is drained; next_frame should need EOF or
    // more data, but we only assert the previous boundary was not corrupted.
}

// ---------------------------------------------------------------------------
// 5. Adaptation-field length 0 (single padding byte) final packet.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_length_zero_final_packet_adaptation_len_zero_immediate() {
    // Choose payload so PES length mod 184 == 183: final TS packet needs one
    // padding byte, encoded as adaptation_field_length == 0.
    let payload_len = 184 * 360 - 15; // +14 header = 184*360 - 1
    let payload = pattern(payload_len, 9);
    let pes = make_pes(0xe0, &payload, false);
    assert!(payload_len > 65_521);
    assert_eq!(pes.len() % 184, 183);

    let mut stream = Vec::new();
    let mut cc = 0u8;
    let mut offset = 0usize;
    let mut first = true;
    while offset < pes.len() {
        let n = (pes.len() - offset).min(184);
        let pkt = ts_packet_adapt(VIDEO_PID, first, cc, 0, &[], &pes[offset..offset + n]);
        if n == 183 {
            assert_eq!(pkt[4], 0, "expected adaptation_field_length == 0");
        }
        stream.extend_from_slice(&pkt);
        cc = (cc + 1) & 0x0f;
        offset += n;
        first = false;
    }

    let (reader, _shared) = FeedReader::new(stream);
    let mut demux = MpegTsReader::new(reader);
    let got = demux.next_frame().expect("next_frame").expect("frame");
    assert_eq!(got, payload);
}

// ---------------------------------------------------------------------------
// 6. Mid-PES padding after threshold without any null packet: guard bypass.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_late_mid_pes_stuffing_packet_does_not_truncate() {
    let payload = pattern(70_000, 10);
    let pes = make_pes(0xe0, &payload, false);

    let mut stream = Vec::new();
    let mut cc = 0u8;
    let mut offset = 0usize;
    let mut first = true;
    for _ in 0..360 {
        stream.extend_from_slice(&ts_packet_payload(
            VIDEO_PID,
            first,
            cc,
            &pes[offset..offset + 184],
        ));
        cc = (cc + 1) & 0x0f;
        offset += 184;
        first = false;
    }
    assert!(offset > 65_535);
    // Pure padding adaptation (flags == 0) carrying 100 bytes of payload.
    let mid = ts_packet_adapt(VIDEO_PID, false, cc, 0, &[], &pes[offset..offset + 100]);
    assert!(mid[4] as usize > 1);
    stream.extend_from_slice(&mid);
    cc = (cc + 1) & 0x0f;
    offset += 100;
    while offset < pes.len() {
        let n = (pes.len() - offset).min(184);
        stream.extend_from_slice(&ts_packet_adapt(
            VIDEO_PID,
            false,
            cc,
            0,
            &[],
            &pes[offset..offset + n],
        ));
        cc = (cc + 1) & 0x0f;
        offset += n;
    }

    let mut demux = MpegTsReader::new(io::Cursor::new(stream));
    let got = demux.next_frame().expect("next_frame").expect("frame");
    if got != payload {
        eprintln!(
            "late mid-PES padding truncated frame: got {} bytes, expected {} bytes",
            got.len(),
            payload.len()
        );
    }
    assert_eq!(
        got.len(),
        payload.len(),
        "late mid-PES padding truncated AU"
    );
    assert!(got == payload, "AU corrupted by late mid-PES padding");
}

// ---------------------------------------------------------------------------
// 7. CBR/muxrate stream whose first null packet arrives after a padded packet.
// ---------------------------------------------------------------------------

#[test]
fn agent3_mpegts_edges_cbr_null_seen_after_mid_pes_padding_does_not_truncate() {
    let payload = pattern(70_000, 11);
    let pes = make_pes(0xe0, &payload, false);

    let mut stream = Vec::new();
    let mut cc = 0u8;
    let mut offset = 0usize;
    let mut first = true;
    for _ in 0..360 {
        stream.extend_from_slice(&ts_packet_payload(
            VIDEO_PID,
            first,
            cc,
            &pes[offset..offset + 184],
        ));
        cc = (cc + 1) & 0x0f;
        offset += 184;
        first = false;
    }
    // A mid-PES padded packet appears before any null packet has been seen.
    let mid = ts_packet_adapt(VIDEO_PID, false, cc, 0, &[], &pes[offset..offset + 100]);
    stream.extend_from_slice(&mid);
    cc = (cc + 1) & 0x0f;
    offset += 100;
    // First null packet arrives only now.
    push_null(&mut stream);
    while offset < pes.len() {
        let n = (pes.len() - offset).min(184);
        stream.extend_from_slice(&ts_packet_adapt(
            VIDEO_PID,
            false,
            cc,
            0,
            &[],
            &pes[offset..offset + n],
        ));
        cc = (cc + 1) & 0x0f;
        offset += n;
    }

    let mut demux = MpegTsReader::new(io::Cursor::new(stream));
    let got = demux.next_frame().expect("next_frame").expect("frame");
    if got != payload {
        eprintln!(
            "mid-PES padding before first null packet truncated frame: got {} bytes, expected {} bytes",
            got.len(),
            payload.len()
        );
    }
    assert_eq!(
        got.len(),
        payload.len(),
        "pre-null mid-PES padding truncated AU"
    );
    assert!(got == payload, "AU corrupted before first null packet");
}
