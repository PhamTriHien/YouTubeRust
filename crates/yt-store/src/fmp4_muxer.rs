use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

fn check_cancelled(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "fMP4 mux cancelled",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct BoxSpan {
    fourcc: [u8; 4],
    start: usize,
    header_len: usize,
    end: usize,
}

impl BoxSpan {
    fn payload<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.start + self.header_len..self.end]
    }
}

#[derive(Clone, Copy, Debug)]
struct StreamBoxHeader {
    fourcc: [u8; 4],
    offset: u64,
    header_len: u64,
    total_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrackKind {
    Video,
    Audio,
}

#[derive(Clone, Debug)]
struct FragmentRef {
    kind: TrackKind,
    file_idx: usize,
    moof_offset: u64,
    moof_len: u64,
    mdat_offset: u64,
    mdat_len: u64,
    decode_time: u64,
    duration: u64,
    timescale: u32,
}

#[derive(Clone, Debug)]
struct TrackMeta {
    orig_track_id: u32,
    mdhd_timescale: u32,
    trex_default_duration: u32,
    trak_box: Vec<u8>,
    trex_box: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
struct MoovParsed {
    mvhd_payload: Vec<u8>,
    mvhd_timescale: u32,
    mvhd_duration: u64,
    mehd_duration: Option<u64>,
    tracks: Vec<(TrackMeta, Option<[u8; 4]>)>,
}

fn read_u32_be(b: &[u8]) -> Option<u32> {
    let arr: [u8; 4] = b.get(..4)?.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn read_u64_be(b: &[u8]) -> Option<u64> {
    let arr: [u8; 8] = b.get(..8)?.try_into().ok()?;
    Some(u64::from_be_bytes(arr))
}

fn scan_boxes(data: &[u8]) -> io::Result<Vec<BoxSpan>> {
    let mut boxes = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let span = parse_box_span(data, offset).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid ISO BMFF box header")
        })?;
        offset = span.end;
        boxes.push(span);
    }
    Ok(boxes)
}

fn parse_box_span(data: &[u8], offset: usize) -> Option<BoxSpan> {
    if offset.checked_add(8)? > data.len() {
        return None;
    }
    let size32 = read_u32_be(&data[offset..])?;
    let fourcc: [u8; 4] = data[offset + 4..offset + 8].try_into().ok()?;
    let (header_len, end) = if size32 == 1 {
        if offset.checked_add(16)? > data.len() {
            return None;
        }
        let size64 = read_u64_be(&data[offset + 8..])?;
        if size64 < 16 {
            return None;
        }
        let sz = usize::try_from(size64).ok()?;
        (16usize, offset.checked_add(sz)?)
    } else if size32 == 0 {
        (8usize, data.len())
    } else {
        if size32 < 8 {
            return None;
        }
        (8usize, offset.checked_add(size32 as usize)?)
    };
    if end > data.len() || offset + header_len > end {
        return None;
    }
    Some(BoxSpan {
        fourcc,
        start: offset,
        header_len,
        end,
    })
}

fn read_stream_box_header<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> io::Result<Option<StreamBoxHeader>> {
    let offset = reader.stream_position()?;
    if offset >= file_len {
        return Ok(None);
    }
    if offset + 8 > file_len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated box header",
        ));
    }
    let mut hdr = [0u8; 8];
    reader.read_exact(&mut hdr)?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (header_len, total_size) = if size32 == 1 {
        if offset + 16 > file_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated extended box header",
            ));
        }
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        let size64 = u64::from_be_bytes(ext);
        if size64 < 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid extended box size",
            ));
        }
        (16u64, size64)
    } else if size32 == 0 {
        (8u64, file_len - offset)
    } else {
        if size32 < 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid box size",
            ));
        }
        (8u64, u64::from(size32))
    };
    if offset.checked_add(total_size).is_none_or(|end| end > file_len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "box extends past end of file",
        ));
    }
    Ok(Some(StreamBoxHeader {
        fourcc,
        offset,
        header_len,
        total_size,
    }))
}

fn build_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    if let Ok(sz32) = u32::try_from(payload.len() + 8) {
        let mut out = Vec::with_capacity(sz32 as usize);
        out.extend_from_slice(&sz32.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    } else {
        let sz64 = (payload.len() as u64) + 16;
        let mut out = Vec::with_capacity(payload.len() + 16);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&sz64.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }
}

fn build_default_ftyp() -> Vec<u8> {
    let mut payload = Vec::with_capacity(20);
    payload.extend_from_slice(b"isom");
    payload.extend_from_slice(&0x200u32.to_be_bytes());
    payload.extend_from_slice(b"isom");
    payload.extend_from_slice(b"iso2");
    payload.extend_from_slice(b"mp41");
    build_box(b"ftyp", &payload)
}

pub fn is_fmp4_init(data: &[u8]) -> bool {
    let mut offset = 0usize;
    let mut found = false;
    while offset < data.len() {
        let Some(span) = parse_box_span(data, offset) else {
            return found;
        };
        if !span
            .fourcc
            .iter()
            .all(|b| b.is_ascii_graphic() || *b == b' ')
        {
            return false;
        }
        if &span.fourcc == b"ftyp" || &span.fourcc == b"moov" {
            found = true;
        }
        offset = span.end;
    }
    found
}

fn parse_mvhd_fields(payload: &[u8]) -> io::Result<(u32, u64)> {
    let version = *payload
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty mvhd box"))?;
    match version {
        0 => {
            if payload.len() < 100 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated mvhd v0 box",
                ));
            }
            let timescale = read_u32_be(&payload[12..16]).unwrap_or(1000).max(1);
            let duration = u64::from(read_u32_be(&payload[16..20]).unwrap_or(0));
            Ok((timescale, duration))
        }
        1 => {
            if payload.len() < 112 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated mvhd v1 box",
                ));
            }
            let timescale = read_u32_be(&payload[20..24]).unwrap_or(1000).max(1);
            let duration = read_u64_be(&payload[24..32]).unwrap_or(0);
            Ok((timescale, duration))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported mvhd version",
        )),
    }
}

fn build_updated_mvhd(orig_payload: &[u8], duration: u64, next_track_id: u32) -> io::Result<Vec<u8>> {
    let version = *orig_payload
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty mvhd"))?;
    let needs_v1 = duration > u64::from(u32::MAX);
    let mut payload = if version == 0 && !needs_v1 {
        let mut p = orig_payload.to_vec();
        if p.len() < 100 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated mvhd v0"));
        }
        p[16..20].copy_from_slice(&(duration as u32).to_be_bytes());
        p[96..100].copy_from_slice(&next_track_id.to_be_bytes());
        p
    } else if version == 0 && needs_v1 {
        if orig_payload.len() < 100 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated mvhd v0"));
        }
        let mut p = Vec::with_capacity(112 + orig_payload.len().saturating_sub(100));
        p.push(1);
        p.extend_from_slice(&orig_payload[1..4]);
        p.extend_from_slice(&u64::from(read_u32_be(&orig_payload[4..8]).unwrap_or(0)).to_be_bytes());
        p.extend_from_slice(&u64::from(read_u32_be(&orig_payload[8..12]).unwrap_or(0)).to_be_bytes());
        p.extend_from_slice(&orig_payload[12..16]);
        p.extend_from_slice(&duration.to_be_bytes());
        p.extend_from_slice(&orig_payload[20..]);
        p[108..112].copy_from_slice(&next_track_id.to_be_bytes());
        p
    } else if version == 1 {
        let mut p = orig_payload.to_vec();
        if p.len() < 112 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated mvhd v1"));
        }
        p[24..32].copy_from_slice(&duration.to_be_bytes());
        p[108..112].copy_from_slice(&next_track_id.to_be_bytes());
        p
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported mvhd version",
        ));
    };
    if payload.len() < 100 {
        payload.resize(100, 0);
    }
    Ok(build_box(b"mvhd", &payload))
}

fn build_mehd_box(fragment_duration: u64) -> Vec<u8> {
    if let Ok(dur32) = u32::try_from(fragment_duration) {
        let mut p = Vec::with_capacity(8);
        p.extend_from_slice(&[0u8; 4]);
        p.extend_from_slice(&dur32.to_be_bytes());
        build_box(b"mehd", &p)
    } else {
        let mut p = Vec::with_capacity(12);
        p.extend_from_slice(&[1u8, 0, 0, 0]);
        p.extend_from_slice(&fragment_duration.to_be_bytes());
        build_box(b"mehd", &p)
    }
}

fn parse_tkhd_track_id(payload: &[u8]) -> Option<u32> {
    let version = *payload.first()?;
    match version {
        0 => read_u32_be(payload.get(12..16)?),
        1 => read_u32_be(payload.get(20..24)?),
        _ => None,
    }
}

fn patch_tkhd_payload(
    payload: &mut [u8],
    new_track_id: u32,
    duration_mvhd_ts: Option<u64>,
) -> io::Result<()> {
    let version = *payload
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty tkhd"))?;
    match version {
        0 => {
            if payload.len() < 84 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated tkhd v0"));
            }
            payload[12..16].copy_from_slice(&new_track_id.to_be_bytes());
            if let Some(dur) = duration_mvhd_ts {
                let clamped = u32::try_from(dur).unwrap_or(u32::MAX);
                payload[20..24].copy_from_slice(&clamped.to_be_bytes());
            }
            Ok(())
        }
        1 => {
            if payload.len() < 96 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated tkhd v1"));
            }
            payload[20..24].copy_from_slice(&new_track_id.to_be_bytes());
            if let Some(dur) = duration_mvhd_ts {
                payload[28..36].copy_from_slice(&dur.to_be_bytes());
            }
            Ok(())
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported tkhd version",
        )),
    }
}

fn parse_mdhd_timescale(payload: &[u8]) -> Option<u32> {
    let version = *payload.first()?;
    match version {
        0 => read_u32_be(payload.get(12..16)?).filter(|&t| t > 0),
        1 => read_u32_be(payload.get(20..24)?).filter(|&t| t > 0),
        _ => None,
    }
}

fn inspect_trak(trak_payload: &[u8]) -> (Option<u32>, u32, Option<[u8; 4]>) {
    let Ok(children) = scan_boxes(trak_payload) else {
        return (None, 1, None);
    };
    let mut track_id = None;
    let mut timescale = 1u32;
    let mut handler = None;
    for child in children {
        match &child.fourcc {
            b"tkhd" => {
                track_id = parse_tkhd_track_id(child.payload(trak_payload));
            }
            b"mdia" => {
                if let Ok(mdia_children) = scan_boxes(child.payload(trak_payload)) {
                    for mc in mdia_children {
                        if &mc.fourcc == b"mdhd"
                            && let Some(ts) = parse_mdhd_timescale(mc.payload(child.payload(trak_payload)))
                        {
                            timescale = ts;
                        } else if &mc.fourcc == b"hdlr" {
                            let hp = mc.payload(child.payload(trak_payload));
                            if let Some(h) = hp.get(8..12)
                                && let Ok(arr) = <[u8; 4]>::try_from(h)
                            {
                                handler = Some(arr);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (track_id, timescale, handler)
}

fn rescale_elst_payload(payload: &[u8], from_ts: u32, to_ts: u32) -> io::Result<Vec<u8>> {
    if from_ts == 0 || from_ts == to_ts {
        return Ok(payload.to_vec());
    }
    if payload.len() < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated elst box",
        ));
    }
    let version = payload[0];
    let flags = &payload[1..4];
    let entry_count = read_u32_be(&payload[4..8]).unwrap_or(0) as usize;
    match version {
        0 => {
            let expected = 8usize.saturating_add(entry_count.saturating_mul(12));
            if payload.len() < expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated elst v0 entries",
                ));
            }
            let mut scaled_entries = Vec::with_capacity(entry_count);
            let mut needs_v1 = false;
            for i in 0..entry_count {
                let off = 8 + i * 12;
                let seg_dur = read_u32_be(&payload[off..off + 4]).unwrap_or(0);
                let media_time =
                    i32::from_be_bytes([payload[off + 4], payload[off + 5], payload[off + 6], payload[off + 7]]);
                let rate = &payload[off + 8..off + 12];
                let new_dur = if seg_dur > 0 {
                    (u128::from(seg_dur) * u128::from(to_ts)) / u128::from(from_ts)
                } else {
                    0
                };
                if new_dur > u128::from(u32::MAX) {
                    needs_v1 = true;
                }
                scaled_entries.push((new_dur, i64::from(media_time), rate));
            }
            if !needs_v1 {
                let mut out = payload.to_vec();
                for (i, (new_dur, _, _)) in scaled_entries.into_iter().enumerate() {
                    let off = 8 + i * 12;
                    out[off..off + 4].copy_from_slice(&(new_dur as u32).to_be_bytes());
                }
                Ok(out)
            } else {
                let mut out = Vec::with_capacity(8 + entry_count * 20);
                out.push(1);
                out.extend_from_slice(flags);
                out.extend_from_slice(&(entry_count as u32).to_be_bytes());
                for (new_dur, media_time, rate) in scaled_entries {
                    let dur64 = u64::try_from(new_dur).unwrap_or(u64::MAX);
                    out.extend_from_slice(&dur64.to_be_bytes());
                    out.extend_from_slice(&media_time.to_be_bytes());
                    out.extend_from_slice(rate);
                }
                Ok(out)
            }
        }
        1 => {
            let expected = 8usize.saturating_add(entry_count.saturating_mul(20));
            if payload.len() < expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated elst v1 entries",
                ));
            }
            let mut out = payload.to_vec();
            for i in 0..entry_count {
                let off = 8 + i * 20;
                let seg_dur = read_u64_be(&payload[off..off + 8]).unwrap_or(0);
                if seg_dur > 0 {
                    let new_dur = (u128::from(seg_dur) * u128::from(to_ts)) / u128::from(from_ts);
                    let dur64 = u64::try_from(new_dur).unwrap_or(u64::MAX);
                    out[off..off + 8].copy_from_slice(&dur64.to_be_bytes());
                }
            }
            Ok(out)
        }
        _ => Ok(payload.to_vec()),
    }
}

fn rescale_edts_box(edts_box: &[u8], from_ts: u32, to_ts: u32) -> io::Result<Vec<u8>> {
    let span = parse_box_span(edts_box, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid edts box"))?;
    let payload = span.payload(edts_box);
    let children = scan_boxes(payload)?;
    let mut out_payload = Vec::with_capacity(payload.len() + 16);
    for child in children {
        if &child.fourcc == b"elst" {
            let scaled = rescale_elst_payload(child.payload(payload), from_ts, to_ts)?;
            out_payload.extend_from_slice(&build_box(b"elst", &scaled));
        } else {
            out_payload.extend_from_slice(&payload[child.start..child.end]);
        }
    }
    Ok(build_box(b"edts", &out_payload))
}

fn patch_trak_box(
    trak_box: &[u8],
    new_track_id: u32,
    duration_mvhd_ts: Option<u64>,
    edts_rescale: Option<(u32, u32)>,
) -> io::Result<Vec<u8>> {
    let span = parse_box_span(trak_box, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid trak box"))?;
    let payload = span.payload(trak_box);
    let children = scan_boxes(payload)?;
    let mut out_payload = Vec::with_capacity(payload.len());
    for child in children {
        if &child.fourcc == b"tkhd" {
            let mut tkhd_p = child.payload(payload).to_vec();
            patch_tkhd_payload(&mut tkhd_p, new_track_id, duration_mvhd_ts)?;
            out_payload.extend_from_slice(&build_box(b"tkhd", &tkhd_p));
        } else if &child.fourcc == b"edts"
            && let Some((from_ts, to_ts)) = edts_rescale
            && from_ts > 0
            && from_ts != to_ts
        {
            out_payload.extend_from_slice(&rescale_edts_box(
                &payload[child.start..child.end],
                from_ts,
                to_ts,
            )?);
        } else {
            out_payload.extend_from_slice(&payload[child.start..child.end]);
        }
    }
    Ok(build_box(b"trak", &out_payload))
}

fn build_trex_box(track_id: u32) -> Vec<u8> {
    let mut p = vec![0u8; 24];
    p[4..8].copy_from_slice(&track_id.to_be_bytes());
    p[8..12].copy_from_slice(&1u32.to_be_bytes());
    build_box(b"trex", &p)
}

fn patch_trex_box(trex_box: &[u8], new_track_id: u32) -> io::Result<Vec<u8>> {
    let span = parse_box_span(trex_box, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid trex box"))?;
    let mut p = span.payload(trex_box).to_vec();
    if p.len() < 24 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated trex"));
    }
    p[4..8].copy_from_slice(&new_track_id.to_be_bytes());
    Ok(build_box(b"trex", &p))
}

struct RawTrak {
    trak_box: Vec<u8>,
    track_id: Option<u32>,
    mdhd_timescale: u32,
    handler: Option<[u8; 4]>,
}

fn parse_moov(moov_payload: &[u8]) -> io::Result<MoovParsed> {
    let children = scan_boxes(moov_payload)?;
    let mut mvhd_payload: Option<Vec<u8>> = None;
    let mut mvhd_timescale = 1000u32;
    let mut mvhd_duration = 0u64;
    let mut mehd_duration: Option<u64> = None;
    let mut raw_traks: Vec<RawTrak> = Vec::new();
    let mut trexes: Vec<(u32, u32, Vec<u8>)> = Vec::new();

    for child in children {
        let p = child.payload(moov_payload);
        match &child.fourcc {
            b"mvhd" => {
                let (ts, dur) = parse_mvhd_fields(p)?;
                mvhd_timescale = ts;
                mvhd_duration = dur;
                mvhd_payload = Some(p.to_vec());
            }
            b"trak" => {
                let (tid, mdhd_ts, handler) = inspect_trak(p);
                raw_traks.push(RawTrak {
                    trak_box: moov_payload[child.start..child.end].to_vec(),
                    track_id: tid,
                    mdhd_timescale: mdhd_ts,
                    handler,
                });
            }
            b"mvex" => {
                for mc in scan_boxes(p)? {
                    let mp = mc.payload(p);
                    if &mc.fourcc == b"mehd" && !mp.is_empty() {
                        let dur = match mp[0] {
                            0 => read_u32_be(mp.get(4..8).unwrap_or(&[])).map(u64::from),
                            1 => read_u64_be(mp.get(4..12).unwrap_or(&[])),
                            _ => None,
                        };
                        if let Some(d) = dur {
                            mehd_duration = Some(d);
                        }
                    } else if &mc.fourcc == b"trex" && mp.len() >= 24 {
                        let tid = read_u32_be(&mp[4..8]).unwrap_or(0);
                        let def_dur = read_u32_be(&mp[12..16]).unwrap_or(0);
                        trexes.push((tid, def_dur, p[mc.start..mc.end].to_vec()));
                    }
                }
            }
            _ => {}
        }
    }

    let mvhd_payload = mvhd_payload
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "moov missing mvhd"))?;
    if raw_traks.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "moov missing trak",
        ));
    }

    let mut tracks = Vec::with_capacity(raw_traks.len());
    for (idx, raw) in raw_traks.into_iter().enumerate() {
        let orig_track_id = raw.track_id.unwrap_or((idx + 1) as u32);
        let matched_trex = trexes
            .iter()
            .find(|(tid, _, _)| *tid == orig_track_id)
            .or_else(|| trexes.get(idx));
        let trex_default_duration = matched_trex.map(|t| t.1).unwrap_or(0);
        let trex_box = matched_trex.map(|t| t.2.clone());
        tracks.push((
            TrackMeta {
                orig_track_id,
                mdhd_timescale: raw.mdhd_timescale,
                trex_default_duration,
                trak_box: raw.trak_box,
                trex_box,
            },
            raw.handler,
        ));
    }

    Ok(MoovParsed {
        mvhd_payload,
        mvhd_timescale,
        mvhd_duration,
        mehd_duration,
        tracks,
    })
}

fn select_track<'a>(moov: &'a MoovParsed, expected_handler: &[u8; 4]) -> &'a TrackMeta {
    moov.tracks
        .iter()
        .find(|(_, h)| h.as_ref() == Some(expected_handler))
        .map(|(meta, _)| meta)
        .unwrap_or(&moov.tracks[0].0)
}

fn read_init_ftyp_and_moov(path: &Path) -> io::Result<(Option<Vec<u8>>, MoovParsed)> {
    let data = std::fs::read(path)?;
    let boxes = scan_boxes(&data)?;
    let mut ftyp = None;
    let mut moov = None;
    for b in boxes {
        if &b.fourcc == b"ftyp" && ftyp.is_none() {
            ftyp = Some(data[b.start..b.end].to_vec());
        } else if &b.fourcc == b"moov" && moov.is_none() {
            moov = Some(parse_moov(b.payload(&data))?);
        }
    }
    let moov =
        moov.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "init missing moov box"))?;
    Ok((ftyp, moov))
}

fn inspect_moof_bytes(moof_bytes: &[u8], trex_default_dur: u32) -> io::Result<(Option<u64>, u64)> {
    let span = parse_box_span(moof_bytes, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid moof box"))?;
    if &span.fourcc != b"moof" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected moof box",
        ));
    }
    let payload = span.payload(moof_bytes);
    let children = scan_boxes(payload)?;
    let mut decode_time: Option<u64> = None;
    let mut total_dur = 0u64;

    for child in children {
        if &child.fourcc != b"traf" {
            continue;
        }
        let tp = child.payload(payload);
        let tchildren = scan_boxes(tp)?;
        let mut tfhd_default_dur: Option<u32> = None;
        for tc in &tchildren {
            let tcp = tc.payload(tp);
            if &tc.fourcc == b"tfhd" && tcp.len() >= 8 {
                let flags = u32::from_be_bytes([0, tcp[1], tcp[2], tcp[3]]);
                let mut cur = 8usize;
                if flags & 0x00_0001 != 0 {
                    cur += 8;
                }
                if flags & 0x00_0002 != 0 {
                    cur += 4;
                }
                if flags & 0x00_0008 != 0
                    && let Some(d) = tcp.get(cur..cur + 4).and_then(read_u32_be)
                {
                    tfhd_default_dur = Some(d);
                }
            } else if &tc.fourcc == b"tfdt" && !tcp.is_empty() && decode_time.is_none() {
                decode_time = match tcp[0] {
                    0 => tcp.get(4..8).and_then(read_u32_be).map(u64::from),
                    1 => tcp.get(4..12).and_then(read_u64_be),
                    _ => None,
                };
            }
        }

        let fallback_dur = tfhd_default_dur.unwrap_or(trex_default_dur);
        for tc in tchildren {
            if &tc.fourcc != b"trun" {
                continue;
            }
            let trp = tc.payload(tp);
            if trp.len() < 8 {
                continue;
            }
            let flags = u32::from_be_bytes([0, trp[1], trp[2], trp[3]]);
            let sample_count = read_u32_be(&trp[4..8]).unwrap_or(0);
            let mut cur = 8usize;
            if flags & 0x00_0001 != 0 {
                cur += 4;
            }
            if flags & 0x00_0004 != 0 {
                cur += 4;
            }
            let has_dur = flags & 0x00_0100 != 0;
            let has_size = flags & 0x00_0200 != 0;
            let has_flags = flags & 0x00_0400 != 0;
            let has_cto = flags & 0x00_0800 != 0;
            if has_dur {
                let entry_size = (usize::from(has_dur)
                    + usize::from(has_size)
                    + usize::from(has_flags)
                    + usize::from(has_cto))
                    * 4;
                for _ in 0..sample_count {
                    if cur + entry_size > trp.len() {
                        break;
                    }
                    if let Some(d) = read_u32_be(&trp[cur..cur + 4]) {
                        total_dur = total_dur.saturating_add(u64::from(d));
                    }
                    cur += entry_size;
                }
            } else {
                total_dur = total_dur
                    .saturating_add(u64::from(sample_count) * u64::from(fallback_dur));
            }
        }
    }

    Ok((decode_time, total_dur))
}

#[derive(Clone, Copy, Debug)]
struct MoofPatchOptions<'a> {
    sequence_number: u32,
    track_id_override: Option<u32>,
    track_id_map: &'a [(u32, u32)],
    orig_moof_offset: u64,
    orig_moof_len: u64,
    orig_mdat_offset: u64,
    output_moof_offset: u64,
}

fn remap_track_id(orig: u32, opts: &MoofPatchOptions<'_>) -> u32 {
    if let Some(tid) = opts.track_id_override {
        return tid;
    }
    opts.track_id_map
        .iter()
        .find(|(from, _)| *from == orig)
        .map(|(_, to)| *to)
        .unwrap_or(orig)
}

fn patch_moof_in_place(moof_bytes: &mut [u8], opts: &MoofPatchOptions<'_>) -> io::Result<()> {
    let span = parse_box_span(moof_bytes, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid moof box"))?;
    let orig_moof_end = opts
        .orig_moof_offset
        .checked_add(opts.orig_moof_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "moof offset overflow"))?;
    let gap_delta = i128::from(orig_moof_end) - i128::from(opts.orig_mdat_offset);

    let payload_base = span.start + span.header_len;
    let payload_end = span.end;
    let children = scan_boxes(&moof_bytes[payload_base..payload_end])?;
    for child in children {
        let abs_payload_start = payload_base + child.start + child.header_len;
        let abs_payload_end = payload_base + child.end;
        if &child.fourcc == b"mfhd" {
            let mp = &mut moof_bytes[abs_payload_start..abs_payload_end];
            if mp.len() < 8 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated mfhd box",
                ));
            }
            mp[4..8].copy_from_slice(&opts.sequence_number.to_be_bytes());
        } else if &child.fourcc == b"traf" {
            let tchildren = scan_boxes(&moof_bytes[abs_payload_start..abs_payload_end])?;
            let mut tfhd_points_at_mdat = false;

            for tc in &tchildren {
                if &tc.fourcc != b"tfhd" {
                    continue;
                }
                let tf_start = abs_payload_start + tc.start + tc.header_len;
                let tf_end = abs_payload_start + tc.end;
                let tp = &mut moof_bytes[tf_start..tf_end];
                if tp.len() < 8 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "truncated tfhd box",
                    ));
                }
                let orig_tid = read_u32_be(&tp[4..8]).unwrap_or(1);
                let new_tid = remap_track_id(orig_tid, opts);
                tp[4..8].copy_from_slice(&new_tid.to_be_bytes());

                let flags = u32::from_be_bytes([0, tp[1], tp[2], tp[3]]);
                if (flags & 0x00_0001 != 0) && tp.len() >= 16 {
                    let orig_base = read_u64_be(&tp[8..16]).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "truncated tfhd base_data_offset")
                    })?;
                    let points_at_mdat = orig_base >= opts.orig_mdat_offset;
                    tfhd_points_at_mdat = points_at_mdat;
                    let rel = i128::from(orig_base) - i128::from(opts.orig_moof_offset);
                    let mut new_base_i128 = i128::from(opts.output_moof_offset)
                        .checked_add(rel)
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "tfhd base_data_offset overflow")
                        })?;
                    if points_at_mdat && gap_delta != 0 {
                        new_base_i128 = new_base_i128.checked_add(gap_delta).ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "tfhd base_data_offset overflow")
                        })?;
                    }
                    let new_base = u64::try_from(new_base_i128).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "tfhd base_data_offset out of range")
                    })?;
                    tp[8..16].copy_from_slice(&new_base.to_be_bytes());
                }
            }

            if gap_delta != 0 && !tfhd_points_at_mdat {
                let delta_i32 = i32::try_from(gap_delta).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "trun data_offset delta overflow")
                })?;
                for tc in &tchildren {
                    if &tc.fourcc != b"trun" {
                        continue;
                    }
                    let tr_start = abs_payload_start + tc.start + tc.header_len;
                    let tr_end = abs_payload_start + tc.end;
                    let trp = &mut moof_bytes[tr_start..tr_end];
                    if trp.len() < 12 {
                        continue;
                    }
                    let tr_flags = u32::from_be_bytes([0, trp[1], trp[2], trp[3]]);
                    if tr_flags & 0x00_0001 != 0 {
                        let orig_off = i32::from_be_bytes([trp[8], trp[9], trp[10], trp[11]]);
                        let new_off = orig_off.checked_add(delta_i32).ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "trun data_offset overflow")
                        })?;
                        trp[8..12].copy_from_slice(&new_off.to_be_bytes());
                    }
                }
            }
        }
    }
    Ok(())
}

fn scan_fragment_file(
    path: &Path,
    kind: TrackKind,
    file_idx: usize,
    timescale: u32,
    trex_default_dur: u32,
    running_decode: &mut u64,
    cancel: Option<&AtomicBool>,
) -> io::Result<Vec<FragmentRef>> {
    check_cancelled(cancel)?;
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut frags = Vec::new();
    let mut pending_moof: Option<(u64, u64, Option<u64>, u64)> = None;

    while let Some(hdr) = read_stream_box_header(&mut reader, file_len)? {
        check_cancelled(cancel)?;
        let body_len = hdr.total_size - hdr.header_len;
        if &hdr.fourcc == b"moof" {
            if let Some(prev) = pending_moof.take() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("moof at {} missing mdat", prev.0),
                ));
            }
            let mut moof_buf = vec![0u8; usize::try_from(hdr.total_size).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "moof box too large")
            })?];
            reader.seek(SeekFrom::Start(hdr.offset))?;
            reader.read_exact(&mut moof_buf)?;
            let (dt, dur) = inspect_moof_bytes(&moof_buf, trex_default_dur)?;
            pending_moof = Some((hdr.offset, hdr.total_size, dt, dur));
        } else if &hdr.fourcc == b"mdat" {
            if let Some((moof_offset, moof_len, dt_opt, dur)) = pending_moof.take() {
                let decode_time = dt_opt.unwrap_or(*running_decode);
                *running_decode = decode_time.saturating_add(dur);
                frags.push(FragmentRef {
                    kind,
                    file_idx,
                    moof_offset,
                    moof_len,
                    mdat_offset: hdr.offset,
                    mdat_len: hdr.total_size,
                    decode_time,
                    duration: dur,
                    timescale: timescale.max(1),
                });
            }
            reader.seek(SeekFrom::Current(body_len as i64))?;
        } else {
            reader.seek(SeekFrom::Current(body_len as i64))?;
        }
    }

    if pending_moof.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trailing moof without mdat",
        ));
    }
    Ok(frags)
}

struct ParsedSingleFileFmp4 {
    ftyp: Option<Vec<u8>>,
    moov: MoovParsed,
    frags: Vec<FragmentRef>,
}

fn scan_single_file_fmp4(
    path: &Path,
    kind: TrackKind,
    expected_handler: &[u8; 4],
    cancel: Option<&AtomicBool>,
) -> io::Result<ParsedSingleFileFmp4> {
    check_cancelled(cancel)?;
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);

    let mut ftyp: Option<Vec<u8>> = None;
    let mut moov: Option<MoovParsed> = None;
    let mut track_timescale = 1000u32;
    let mut trex_default_dur = 0u32;
    let mut frags = Vec::new();
    let mut pending_moof: Option<(u64, u64, Option<u64>, u64)> = None;
    let mut running_decode = 0u64;

    while let Some(hdr) = read_stream_box_header(&mut reader, file_len)? {
        check_cancelled(cancel)?;
        let body_len = hdr.total_size - hdr.header_len;
        match &hdr.fourcc {
            b"ftyp" => {
                let mut buf = vec![0u8; usize::try_from(hdr.total_size).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "ftyp box too large")
                })?];
                reader.seek(SeekFrom::Start(hdr.offset))?;
                reader.read_exact(&mut buf)?;
                if ftyp.is_none() {
                    ftyp = Some(buf);
                }
            }
            b"moov" => {
                let mut buf = vec![0u8; usize::try_from(body_len).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "moov box too large")
                })?];
                reader.read_exact(&mut buf)?;
                let parsed = parse_moov(&buf)?;
                let trk = select_track(&parsed, expected_handler);
                track_timescale = trk.mdhd_timescale.max(1);
                trex_default_dur = trk.trex_default_duration;
                moov = Some(parsed);
            }
            b"moof" => {
                if moov.is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "moof appeared before moov",
                    ));
                }
                if pending_moof.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "consecutive moof without mdat",
                    ));
                }
                let mut moof_buf = vec![0u8; usize::try_from(hdr.total_size).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "moof box too large")
                })?];
                reader.seek(SeekFrom::Start(hdr.offset))?;
                reader.read_exact(&mut moof_buf)?;
                let (dt, dur) = inspect_moof_bytes(&moof_buf, trex_default_dur)?;
                pending_moof = Some((hdr.offset, hdr.total_size, dt, dur));
            }
            b"mdat" => {
                if let Some((moof_offset, moof_len, dt_opt, dur)) = pending_moof.take() {
                    let decode_time = dt_opt.unwrap_or(running_decode);
                    running_decode = decode_time.saturating_add(dur);
                    frags.push(FragmentRef {
                        kind,
                        file_idx: 0,
                        moof_offset,
                        moof_len,
                        mdat_offset: hdr.offset,
                        mdat_len: hdr.total_size,
                        decode_time,
                        duration: dur,
                        timescale: track_timescale,
                    });
                }
                reader.seek(SeekFrom::Current(body_len as i64))?;
            }
            _ => {
                reader.seek(SeekFrom::Current(body_len as i64))?;
            }
        }
    }

    if pending_moof.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trailing moof without mdat",
        ));
    }
    let moov = moov.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing moov box in fMP4")
    })?;
    if frags.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing moof fragments in fMP4",
        ));
    }
    Ok(ParsedSingleFileFmp4 { ftyp, moov, frags })
}

fn convert_duration(dur: u64, from_ts: u32, to_ts: u32) -> u64 {
    if dur == 0 || from_ts == 0 {
        return 0;
    }
    if from_ts == to_ts {
        return dur;
    }
    let scaled = (u128::from(dur) * u128::from(to_ts)) / u128::from(from_ts);
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

fn compute_total_mvhd_duration(
    v_frags: &[FragmentRef],
    v_ts: u32,
    a_frags: &[FragmentRef],
    a_ts: u32,
    mvhd_ts: u32,
    duration_secs: Option<u64>,
    existing_dur: u64,
) -> u64 {
    let v_sum: u64 = v_frags.iter().map(|f| f.duration).sum();
    let a_sum: u64 = a_frags.iter().map(|f| f.duration).sum();
    let v_mvhd = convert_duration(v_sum, v_ts, mvhd_ts);
    let a_mvhd = convert_duration(a_sum, a_ts, mvhd_ts);
    let computed = v_mvhd.max(a_mvhd);
    if computed > 0 {
        return computed;
    }
    if let Some(secs) = duration_secs.filter(|&s| s > 0) {
        return secs.saturating_mul(u64::from(mvhd_ts));
    }
    existing_dur
}

#[derive(Clone, Debug)]
struct TfraEntry {
    time: u64,
    moof_offset: u64,
    traf_number: u8,
    trun_number: u8,
    sample_number: u8,
}

fn build_tfra_box(track_id: u32, entries: &[TfraEntry]) -> Vec<u8> {
    let use_v1 = entries
        .iter()
        .any(|e| e.time > u64::from(u32::MAX) || e.moof_offset > u64::from(u32::MAX));
    let entry_size = if use_v1 { 19 } else { 11 };
    let mut payload = Vec::with_capacity(16 + entries.len() * entry_size);
    payload.push(u8::from(use_v1));
    payload.extend_from_slice(&[0u8; 3]);
    payload.extend_from_slice(&track_id.to_be_bytes());
    payload.extend_from_slice(&0u32.to_be_bytes());
    let count = u32::try_from(entries.len()).unwrap_or(u32::MAX);
    payload.extend_from_slice(&count.to_be_bytes());
    for e in entries.iter().take(count as usize) {
        if use_v1 {
            payload.extend_from_slice(&e.time.to_be_bytes());
            payload.extend_from_slice(&e.moof_offset.to_be_bytes());
        } else {
            payload.extend_from_slice(&(e.time as u32).to_be_bytes());
            payload.extend_from_slice(&(e.moof_offset as u32).to_be_bytes());
        }
        payload.push(e.traf_number);
        payload.push(e.trun_number);
        payload.push(e.sample_number);
    }
    build_box(b"tfra", &payload)
}

fn build_mfra_box(tracks: &[(u32, Vec<TfraEntry>)]) -> Option<Vec<u8>> {
    let mut tfra_bytes = Vec::new();
    for (track_id, entries) in tracks {
        if !entries.is_empty() {
            tfra_bytes.extend_from_slice(&build_tfra_box(*track_id, entries));
        }
    }
    if tfra_bytes.is_empty() {
        return None;
    }
    let total_size = 8u64.checked_add(tfra_bytes.len() as u64)?.checked_add(16)?;
    let total_u32 = u32::try_from(total_size).ok()?;
    let mut mfro_payload = Vec::with_capacity(8);
    mfro_payload.extend_from_slice(&[0u8; 4]);
    mfro_payload.extend_from_slice(&total_u32.to_be_bytes());
    let mfro_box = build_box(b"mfro", &mfro_payload);

    let mut mfra_payload = Vec::with_capacity(tfra_bytes.len() + mfro_box.len());
    mfra_payload.extend_from_slice(&tfra_bytes);
    mfra_payload.extend_from_slice(&mfro_box);
    Some(build_box(b"mfra", &mfra_payload))
}

fn build_merged_moov(
    v_moov: &MoovParsed,
    a_mvhd_timescale: u32,
    v_track: &TrackMeta,
    a_track: &TrackMeta,
    mvhd_duration: u64,
) -> io::Result<Vec<u8>> {
    let mvhd_box = build_updated_mvhd(&v_moov.mvhd_payload, mvhd_duration, 3)?;
    let tkhd_dur = if mvhd_duration > 0 {
        Some(mvhd_duration)
    } else {
        None
    };
    let v_trak = patch_trak_box(&v_track.trak_box, 1, tkhd_dur, None)?;
    let a_rescale = (a_mvhd_timescale > 0 && a_mvhd_timescale != v_moov.mvhd_timescale)
        .then_some((a_mvhd_timescale, v_moov.mvhd_timescale));
    let a_trak = patch_trak_box(&a_track.trak_box, 2, tkhd_dur, a_rescale)?;

    let mut mvex_payload = Vec::new();
    if mvhd_duration > 0 {
        mvex_payload.extend_from_slice(&build_mehd_box(mvhd_duration));
    }
    let v_trex = match &v_track.trex_box {
        Some(t) => patch_trex_box(t, 1)?,
        None => build_trex_box(1),
    };
    let a_trex = match &a_track.trex_box {
        Some(t) => patch_trex_box(t, 2)?,
        None => build_trex_box(2),
    };
    mvex_payload.extend_from_slice(&v_trex);
    mvex_payload.extend_from_slice(&a_trex);
    let mvex_box = build_box(b"mvex", &mvex_payload);

    let mut moov_payload =
        Vec::with_capacity(mvhd_box.len() + v_trak.len() + a_trak.len() + mvex_box.len());
    moov_payload.extend_from_slice(&mvhd_box);
    moov_payload.extend_from_slice(&v_trak);
    moov_payload.extend_from_slice(&a_trak);
    moov_payload.extend_from_slice(&mvex_box);
    Ok(build_box(b"moov", &moov_payload))
}

fn compare_fragments(a: &FragmentRef, b: &FragmentRef) -> std::cmp::Ordering {
    let lhs = u128::from(a.decode_time) * u128::from(b.timescale.max(1));
    let rhs = u128::from(b.decode_time) * u128::from(a.timescale.max(1));
    lhs.cmp(&rhs)
        .then_with(|| a.file_idx.cmp(&b.file_idx))
        .then_with(|| match (a.kind, b.kind) {
            (TrackKind::Video, TrackKind::Audio) => std::cmp::Ordering::Less,
            (TrackKind::Audio, TrackKind::Video) => std::cmp::Ordering::Greater,
            _ => std::cmp::Ordering::Equal,
        })
        .then_with(|| a.moof_offset.cmp(&b.moof_offset))
}

fn stream_copy_exact<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    len: u64,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    if cancel.is_none() {
        let mut limited = reader.take(len);
        let copied = io::copy(&mut limited, writer)?;
        if copied != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF while streaming mdat",
            ));
        }
        return Ok(());
    }
    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        check_cancelled(cancel)?;
        let to_read = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = reader.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF while streaming mdat",
            ));
        }
        writer.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}

fn open_or_reuse_track_reader<'a>(
    slot: &'a mut Option<(usize, BufReader<File>)>,
    paths: &[PathBuf],
    file_idx: usize,
) -> io::Result<&'a mut BufReader<File>> {
    let needs_open = slot.as_ref().is_none_or(|(idx, _)| *idx != file_idx);
    if needs_open {
        let reader = BufReader::new(File::open(&paths[file_idx])?);
        *slot = Some((file_idx, reader));
    }
    Ok(&mut slot.as_mut().expect("reader slot populated").1)
}

fn write_interleaved_fragments(
    writer: &mut BufWriter<File>,
    mut out_pos: u64,
    frags: &[FragmentRef],
    v_paths: &[PathBuf],
    a_paths: &[PathBuf],
    single_file_mode: bool,
    cancel: Option<&AtomicBool>,
) -> io::Result<(Vec<TfraEntry>, Vec<TfraEntry>)> {
    let mut cached_v: Option<(usize, BufReader<File>)> = if single_file_mode && !v_paths.is_empty() {
        Some((0, BufReader::new(File::open(&v_paths[0])?)))
    } else {
        None
    };
    let mut cached_a: Option<(usize, BufReader<File>)> = if single_file_mode && !a_paths.is_empty() {
        Some((0, BufReader::new(File::open(&a_paths[0])?)))
    } else {
        None
    };
    let mut v_entries = Vec::new();
    let mut a_entries = Vec::new();

    for (idx, frag) in frags.iter().enumerate() {
        check_cancelled(cancel)?;
        let seq_num = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let (target_track_id, reader) = match frag.kind {
            TrackKind::Video => (
                1u32,
                open_or_reuse_track_reader(&mut cached_v, v_paths, frag.file_idx)?,
            ),
            TrackKind::Audio => (
                2u32,
                open_or_reuse_track_reader(&mut cached_a, a_paths, frag.file_idx)?,
            ),
        };

        reader.seek(SeekFrom::Start(frag.moof_offset))?;
        let moof_len_usize = usize::try_from(frag.moof_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "moof box too large"))?;
        let mut moof_buf = vec![0u8; moof_len_usize];
        reader.read_exact(&mut moof_buf)?;
        patch_moof_in_place(
            &mut moof_buf,
            &MoofPatchOptions {
                sequence_number: seq_num,
                track_id_override: Some(target_track_id),
                track_id_map: &[],
                orig_moof_offset: frag.moof_offset,
                orig_moof_len: frag.moof_len,
                orig_mdat_offset: frag.mdat_offset,
                output_moof_offset: out_pos,
            },
        )?;
        let tfra_entry = TfraEntry {
            time: frag.decode_time,
            moof_offset: out_pos,
            traf_number: 1,
            trun_number: 1,
            sample_number: 1,
        };
        match frag.kind {
            TrackKind::Video => v_entries.push(tfra_entry),
            TrackKind::Audio => a_entries.push(tfra_entry),
        }

        writer.write_all(&moof_buf)?;
        out_pos = out_pos.saturating_add(frag.moof_len);

        reader.seek(SeekFrom::Start(frag.mdat_offset))?;
        stream_copy_exact(reader, writer, frag.mdat_len, cancel)?;
        out_pos = out_pos.saturating_add(frag.mdat_len);
    }

    check_cancelled(cancel)?;
    if let Some(mfra_box) = build_mfra_box(&[(1, v_entries.clone()), (2, a_entries.clone())]) {
        writer.write_all(&mfra_box)?;
    }

    writer.flush()?;
    Ok((v_entries, a_entries))
}

pub fn mux_fmp4_files(
    v_init: &Path,
    v_segs: &[PathBuf],
    a_init: &Path,
    a_segs: &[PathBuf],
    dst_mp4: &Path,
    duration_secs: Option<u64>,
) -> io::Result<()> {
    mux_fmp4_files_cancellable(v_init, v_segs, a_init, a_segs, dst_mp4, duration_secs, None)
}

pub fn mux_fmp4_files_cancellable(
    v_init: &Path,
    v_segs: &[PathBuf],
    a_init: &Path,
    a_segs: &[PathBuf],
    dst_mp4: &Path,
    duration_secs: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    if v_segs.is_empty() || a_segs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing video or audio fMP4 segments",
        ));
    }

    let (v_ftyp, v_moov) = read_init_ftyp_and_moov(v_init)?;
    let (a_ftyp, a_moov) = read_init_ftyp_and_moov(a_init)?;
    let v_track = select_track(&v_moov, b"vide");
    let a_track = select_track(&a_moov, b"soun");

    let mut v_frags = Vec::with_capacity(v_segs.len());
    let mut v_running = 0u64;
    for (idx, seg) in v_segs.iter().enumerate() {
        let mut part = scan_fragment_file(
            seg,
            TrackKind::Video,
            idx,
            v_track.mdhd_timescale,
            v_track.trex_default_duration,
            &mut v_running,
            cancel,
        )?;
        v_frags.append(&mut part);
    }

    let mut a_frags = Vec::with_capacity(a_segs.len());
    let mut a_running = 0u64;
    for (idx, seg) in a_segs.iter().enumerate() {
        let mut part = scan_fragment_file(
            seg,
            TrackKind::Audio,
            idx,
            a_track.mdhd_timescale,
            a_track.trex_default_duration,
            &mut a_running,
            cancel,
        )?;
        a_frags.append(&mut part);
    }

    if v_frags.is_empty() || a_frags.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no moof/mdat fragments found in fMP4 segments",
        ));
    }

    let existing_v_dur = v_moov.mehd_duration.unwrap_or(v_moov.mvhd_duration);
    let existing_a_dur = convert_duration(
        a_moov.mehd_duration.unwrap_or(a_moov.mvhd_duration),
        a_moov.mvhd_timescale,
        v_moov.mvhd_timescale,
    );
    let mvhd_dur = compute_total_mvhd_duration(
        &v_frags,
        v_track.mdhd_timescale,
        &a_frags,
        a_track.mdhd_timescale,
        v_moov.mvhd_timescale,
        duration_secs,
        existing_v_dur.max(existing_a_dur),
    );

    let ftyp_box = v_ftyp.or(a_ftyp).unwrap_or_else(build_default_ftyp);
    let moov_box = build_merged_moov(&v_moov, a_moov.mvhd_timescale, v_track, a_track, mvhd_dur)?;

    let mut all_frags = Vec::with_capacity(v_frags.len() + a_frags.len());
    all_frags.append(&mut v_frags);
    all_frags.append(&mut a_frags);
    all_frags.sort_by(compare_fragments);

    let res = (|| -> io::Result<()> {
        check_cancelled(cancel)?;
        let out_file = File::create(dst_mp4)?;
        let mut writer = BufWriter::new(out_file);
        writer.write_all(&ftyp_box)?;
        writer.write_all(&moov_box)?;
        let out_pos = (ftyp_box.len() + moov_box.len()) as u64;
        write_interleaved_fragments(
            &mut writer,
            out_pos,
            &all_frags,
            v_segs,
            a_segs,
            false,
            cancel,
        )?;
        Ok(())
    })();

    if res.is_err() {
        let _ = std::fs::remove_file(dst_mp4);
    }
    res
}

pub fn mux_two_fmp4_files(
    video_mp4: &Path,
    audio_mp4: &Path,
    dst_mp4: &Path,
    duration_secs: Option<u64>,
) -> io::Result<()> {
    mux_two_fmp4_files_cancellable(video_mp4, audio_mp4, dst_mp4, duration_secs, None)
}

pub fn mux_two_fmp4_files_cancellable(
    video_mp4: &Path,
    audio_mp4: &Path,
    dst_mp4: &Path,
    duration_secs: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    let v_parsed = scan_single_file_fmp4(video_mp4, TrackKind::Video, b"vide", cancel)?;
    let a_parsed = scan_single_file_fmp4(audio_mp4, TrackKind::Audio, b"soun", cancel)?;

    let v_track = select_track(&v_parsed.moov, b"vide");
    let a_track = select_track(&a_parsed.moov, b"soun");

    let existing_v_dur = v_parsed
        .moov
        .mehd_duration
        .unwrap_or(v_parsed.moov.mvhd_duration);
    let existing_a_dur = convert_duration(
        a_parsed
            .moov
            .mehd_duration
            .unwrap_or(a_parsed.moov.mvhd_duration),
        a_parsed.moov.mvhd_timescale,
        v_parsed.moov.mvhd_timescale,
    );
    let mvhd_dur = compute_total_mvhd_duration(
        &v_parsed.frags,
        v_track.mdhd_timescale,
        &a_parsed.frags,
        a_track.mdhd_timescale,
        v_parsed.moov.mvhd_timescale,
        duration_secs,
        existing_v_dur.max(existing_a_dur),
    );

    let ftyp_box = v_parsed
        .ftyp
        .or(a_parsed.ftyp)
        .unwrap_or_else(build_default_ftyp);
    let moov_box = build_merged_moov(
        &v_parsed.moov,
        a_parsed.moov.mvhd_timescale,
        v_track,
        a_track,
        mvhd_dur,
    )?;

    let mut all_frags = Vec::with_capacity(v_parsed.frags.len() + a_parsed.frags.len());
    all_frags.extend(v_parsed.frags);
    all_frags.extend(a_parsed.frags);
    all_frags.sort_by(compare_fragments);

    let v_paths = [video_mp4.to_path_buf()];
    let a_paths = [audio_mp4.to_path_buf()];

    let res = (|| -> io::Result<()> {
        check_cancelled(cancel)?;
        let out_file = File::create(dst_mp4)?;
        let mut writer = BufWriter::new(out_file);
        writer.write_all(&ftyp_box)?;
        writer.write_all(&moov_box)?;
        let out_pos = (ftyp_box.len() + moov_box.len()) as u64;
        write_interleaved_fragments(
            &mut writer,
            out_pos,
            &all_frags,
            &v_paths,
            &a_paths,
            true,
            cancel,
        )?;
        Ok(())
    })();

    if res.is_err() {
        let _ = std::fs::remove_file(dst_mp4);
    }
    res
}

fn build_sidx_box(
    reference_id: u32,
    timescale: u32,
    earliest_pts: u64,
    frags: &[FragmentRef],
) -> io::Result<Option<Vec<u8>>> {
    let Ok(ref_count) = u16::try_from(frags.len()) else {
        return Ok(None);
    };
    let use_v1 = earliest_pts > u64::from(u32::MAX);
    let mut payload = Vec::with_capacity(28 + frags.len() * 12);
    payload.push(u8::from(use_v1));
    payload.extend_from_slice(&[0u8; 3]);
    payload.extend_from_slice(&reference_id.to_be_bytes());
    payload.extend_from_slice(&timescale.max(1).to_be_bytes());
    if use_v1 {
        payload.extend_from_slice(&earliest_pts.to_be_bytes());
        payload.extend_from_slice(&0u64.to_be_bytes());
    } else {
        payload.extend_from_slice(&(earliest_pts as u32).to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes());
    }
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(&ref_count.to_be_bytes());

    for frag in frags {
        let Ok(ref_size) = u32::try_from(frag.moof_len + frag.mdat_len) else {
            return Ok(None);
        };
        if ref_size & 0x8000_0000 != 0 {
            return Ok(None);
        }
        let sub_dur = u32::try_from(frag.duration).unwrap_or(u32::MAX);
        payload.extend_from_slice(&ref_size.to_be_bytes());
        payload.extend_from_slice(&sub_dur.to_be_bytes());
        payload.extend_from_slice(&0x9000_0000u32.to_be_bytes());
    }

    Ok(Some(build_box(b"sidx", &payload)))
}

fn build_single_track_moov(
    moov: &MoovParsed,
    track: &TrackMeta,
    track_id: u32,
    mvhd_duration: u64,
) -> io::Result<Vec<u8>> {
    let mvhd_box = build_updated_mvhd(&moov.mvhd_payload, mvhd_duration, track_id + 1)?;
    let tkhd_dur = if mvhd_duration > 0 {
        Some(mvhd_duration)
    } else {
        None
    };
    let trak_box = patch_trak_box(&track.trak_box, track_id, tkhd_dur, None)?;

    let mut mvex_payload = Vec::new();
    if mvhd_duration > 0 {
        mvex_payload.extend_from_slice(&build_mehd_box(mvhd_duration));
    }
    let trex_box = match &track.trex_box {
        Some(t) => patch_trex_box(t, track_id)?,
        None => build_trex_box(track_id),
    };
    mvex_payload.extend_from_slice(&trex_box);
    let mvex_box = build_box(b"mvex", &mvex_payload);

    let mut moov_payload = Vec::with_capacity(mvhd_box.len() + trak_box.len() + mvex_box.len());
    moov_payload.extend_from_slice(&mvhd_box);
    moov_payload.extend_from_slice(&trak_box);
    moov_payload.extend_from_slice(&mvex_box);
    Ok(build_box(b"moov", &moov_payload))
}

const ADTS_SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

const HLS_TIMESTAMP_PRIV_OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";

fn synchsafe_u32(b: &[u8]) -> usize {
    ((usize::from(b[0]) & 0x7f) << 21)
        | ((usize::from(b[1]) & 0x7f) << 14)
        | ((usize::from(b[2]) & 0x7f) << 7)
        | (usize::from(b[3]) & 0x7f)
}

fn parse_id3v2_hls_pts(tag_body: &[u8], ver_major: u8, flags: u8) -> Option<u64> {
    let mut off = 0usize;
    if (flags & 0x40) != 0 {
        let ext_head = tag_body.get(..4)?;
        let ext_skip = if ver_major >= 4 {
            synchsafe_u32(ext_head)
        } else {
            4usize.saturating_add(read_u32_be(ext_head).unwrap_or(0) as usize)
        };
        if ext_skip > tag_body.len() {
            return None;
        }
        off = ext_skip;
    }
    while off + 10 <= tag_body.len() {
        let frame_id = &tag_body[off..off + 4];
        if frame_id[0] == 0 {
            break;
        }
        let frame_size = if ver_major >= 4 {
            synchsafe_u32(&tag_body[off + 4..off + 8])
        } else {
            read_u32_be(&tag_body[off + 4..off + 8]).unwrap_or(0) as usize
        };
        let frame_start = off + 10;
        let frame_end = frame_start.saturating_add(frame_size);
        if frame_size == 0 || frame_end > tag_body.len() {
            break;
        }
        if frame_id == b"PRIV"
            && let Some(rest) = tag_body[frame_start..frame_end].strip_prefix(HLS_TIMESTAMP_PRIV_OWNER)
            && let Some(raw_pts) = rest.get(..8).and_then(read_u64_be)
        {
            return Some(raw_pts & 0x1_FFFF_FFFF);
        }
        off = frame_end;
    }
    None
}

fn inspect_and_strip_leading_id3v2(mut bytes: &[u8]) -> (Option<u64>, &[u8]) {
    let mut pts_90k = None;
    while bytes.len() >= 10
        && bytes.starts_with(b"ID3")
        && bytes[3] < 0xff
        && bytes[4] < 0xff
        && bytes[6..10].iter().all(|b| (b & 0x80) == 0)
    {
        let tag_len = synchsafe_u32(&bytes[6..10]);
        let footer_len = if (bytes[5] & 0x10) != 0 { 10 } else { 0 };
        let total = 10usize.saturating_add(tag_len).saturating_add(footer_len);
        if total > bytes.len() {
            break;
        }
        if pts_90k.is_none() {
            pts_90k = parse_id3v2_hls_pts(&bytes[10..10 + tag_len], bytes[3], bytes[5]);
        }
        bytes = &bytes[total..];
    }
    (pts_90k, bytes)
}

fn strip_leading_id3v2(bytes: &[u8]) -> &[u8] {
    inspect_and_strip_leading_id3v2(bytes).1
}

pub fn is_adts_audio_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4096];
    let Ok(n) = f.read(&mut head) else {
        return false;
    };
    let stripped = strip_leading_id3v2(&head[..n]);
    stripped.len() >= 7 && stripped[0] == 0xff && (stripped[1] & 0xf0) == 0xf0
}

struct AdtsSegmentParsed {
    obj_type: u8,
    freq_idx: u8,
    chan_cfg: u8,
    sample_rate: u32,
    pts_90k: Option<u64>,
    total_samples: u64,
    sample_sizes: Vec<u32>,
    sample_durations: Vec<u32>,
    mdat_payload: Vec<u8>,
}

fn parse_adts_segment(path: &Path) -> io::Result<AdtsSegmentParsed> {
    let raw = std::fs::read(path)?;
    let (mut pts_90k, data) = inspect_and_strip_leading_id3v2(&raw);
    let mut pos = 0usize;
    let mut meta: Option<(u8, u8, u8, u32)> = None;
    let mut sample_sizes = Vec::new();
    let mut sample_durations = Vec::new();
    let mut total_samples = 0u64;
    let mut mdat_payload = Vec::with_capacity(data.len());

    while pos < data.len() {
        let (mid_pts, rest) = inspect_and_strip_leading_id3v2(&data[pos..]);
        if pts_90k.is_none() {
            pts_90k = mid_pts;
        }
        pos = data.len() - rest.len();
        if pos >= data.len() {
            break;
        }
        if data.len() - pos < 7 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated ADTS frame header",
            ));
        }
        if data[pos] != 0xff || (data[pos + 1] & 0xf0) != 0xf0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing ADTS syncword",
            ));
        }
        let protection_absent = (data[pos + 1] & 0x01) != 0;
        let rdb_minus_1 = usize::from(data[pos + 6] & 0x03);
        let num_blocks = rdb_minus_1 + 1;
        let hdr_len = if protection_absent {
            7usize
        } else {
            9usize + 2 * rdb_minus_1
        };
        let obj_type = ((data[pos + 2] >> 6) & 0x03) + 1;
        let freq_idx = (data[pos + 2] >> 2) & 0x0f;
        let sample_rate = *ADTS_SAMPLE_RATES
            .get(usize::from(freq_idx))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid ADTS sample rate"))?;
        let chan_cfg = ((data[pos + 2] & 0x01) << 2) | ((data[pos + 3] >> 6) & 0x03);
        let frame_len = (usize::from(data[pos + 3] & 0x03) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | (usize::from(data[pos + 5]) >> 5);
        if frame_len < hdr_len || pos + frame_len > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ADTS frame length",
            ));
        }
        if meta.is_none() {
            meta = Some((obj_type, freq_idx, chan_cfg, sample_rate));
        }

        let mut split_done = false;
        if !protection_absent && rdb_minus_1 > 0 {
            let mut offsets = Vec::with_capacity(num_blocks + 1);
            offsets.push(hdr_len);
            let mut valid = true;
            for b in 0..rdb_minus_1 {
                let p_off = pos + 7 + b * 2;
                let blk_pos = usize::from(u16::from_be_bytes([data[p_off], data[p_off + 1]]));
                if blk_pos <= *offsets.last().unwrap_or(&0) || blk_pos >= frame_len {
                    valid = false;
                    break;
                }
                offsets.push(blk_pos);
            }
            offsets.push(frame_len);
            if valid {
                for w in offsets.windows(2) {
                    let block_end = w[1];
                    let payload_end = if block_end < frame_len && block_end >= w[0] + 2 {
                        block_end - 2
                    } else {
                        block_end
                    };
                    let au = &data[pos + w[0]..pos + payload_end];
                    let au_len = u32::try_from(au.len()).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "ADTS frame too large")
                    })?;
                    sample_sizes.push(au_len);
                    sample_durations.push(1024);
                    total_samples = total_samples.saturating_add(1024);
                    mdat_payload.extend_from_slice(au);
                }
                split_done = true;
            }
        }

        if !split_done {
            let au = &data[pos + hdr_len..pos + frame_len];
            let au_len = u32::try_from(au.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ADTS frame too large"))?;
            let dur = (num_blocks as u32).saturating_mul(1024);
            sample_sizes.push(au_len);
            sample_durations.push(dur);
            total_samples = total_samples.saturating_add(u64::from(dur));
            mdat_payload.extend_from_slice(au);
        }
        pos += frame_len;
    }

    let (obj_type, freq_idx, chan_cfg, sample_rate) = meta.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "ADTS segment contains no frames")
    })?;
    Ok(AdtsSegmentParsed {
        obj_type,
        freq_idx,
        chan_cfg,
        sample_rate,
        pts_90k,
        total_samples,
        sample_sizes,
        sample_durations,
        mdat_payload,
    })
}

fn build_esds_descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + body.len());
    out.push(tag);
    out.push(u8::try_from(body.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(body);
    out
}

struct AacTrackSpec {
    track_id: u32,
    sample_rate: u32,
    obj_type: u8,
    freq_idx: u8,
    chan_cfg: u8,
    mvhd_duration: u64,
    avg_bitrate: u32,
    max_bitrate: u32,
    elst_entries: Vec<(u64, i64)>,
}

fn build_elst_box(entries: &[(u64, i64)]) -> Vec<u8> {
    let needs_v1 = entries
        .iter()
        .any(|&(dur, mt)| dur > u64::from(u32::MAX) || mt > i64::from(i32::MAX) || mt < i64::from(i32::MIN));
    let mut p = Vec::with_capacity(8 + entries.len() * if needs_v1 { 20 } else { 12 });
    p.push(u8::from(needs_v1));
    p.extend_from_slice(&[0u8; 3]);
    let count = u32::try_from(entries.len()).unwrap_or(u32::MAX);
    p.extend_from_slice(&count.to_be_bytes());
    for &(dur, mt) in entries.iter().take(count as usize) {
        if needs_v1 {
            p.extend_from_slice(&dur.to_be_bytes());
            p.extend_from_slice(&mt.to_be_bytes());
        } else {
            p.extend_from_slice(&(dur as u32).to_be_bytes());
            p.extend_from_slice(&(mt as i32).to_be_bytes());
        }
        p.extend_from_slice(&1i16.to_be_bytes());
        p.extend_from_slice(&0i16.to_be_bytes());
    }
    build_box(b"elst", &p)
}

fn extract_trak_elst_media_time(trak_box: &[u8]) -> Option<i64> {
    let trak_span = parse_box_span(trak_box, 0)?;
    let trak_p = trak_span.payload(trak_box);
    let edts_span = scan_boxes(trak_p)
        .ok()?
        .into_iter()
        .find(|b| &b.fourcc == b"edts")?;
    let edts_p = edts_span.payload(trak_p);
    let elst_span = scan_boxes(edts_p)
        .ok()?
        .into_iter()
        .find(|b| &b.fourcc == b"elst")?;
    let elst_p = elst_span.payload(edts_p);
    if elst_p.len() < 8 {
        return None;
    }
    let version = elst_p[0];
    let entry_count = read_u32_be(&elst_p[4..8])? as usize;
    match version {
        0 => {
            for i in 0..entry_count {
                let off = 8 + i * 12;
                let mt_bytes: [u8; 4] = elst_p.get(off + 4..off + 8)?.try_into().ok()?;
                let mt = i64::from(i32::from_be_bytes(mt_bytes));
                if mt >= 0 {
                    return Some(mt);
                }
            }
            None
        }
        1 => {
            for i in 0..entry_count {
                let off = 8 + i * 20;
                let mt_bytes: [u8; 8] = elst_p.get(off + 8..off + 16)?.try_into().ok()?;
                let mt = i64::from_be_bytes(mt_bytes);
                if mt >= 0 {
                    return Some(mt);
                }
            }
            None
        }
        _ => None,
    }
}

fn build_aac_trak_box(spec: &AacTrackSpec) -> Vec<u8> {
    let track_id = spec.track_id;
    let sample_rate = spec.sample_rate;
    let obj_type = spec.obj_type;
    let freq_idx = spec.freq_idx;
    let chan_cfg = spec.chan_cfg;
    let mvhd_duration = spec.mvhd_duration;
    let avg_bitrate = spec.avg_bitrate;
    let max_bitrate = spec.max_bitrate;
    let mut tkhd = Vec::with_capacity(84);
    tkhd.extend_from_slice(&[0, 0, 0, 3]);
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&track_id.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 4]);
    let tkhd_dur = u32::try_from(mvhd_duration).unwrap_or(u32::MAX);
    tkhd.extend_from_slice(&tkhd_dur.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&0i16.to_be_bytes());
    tkhd.extend_from_slice(&0i16.to_be_bytes());
    tkhd.extend_from_slice(&0x0100i16.to_be_bytes());
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    for word in [0x0001_0000i32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tkhd.extend_from_slice(&word.to_be_bytes());
    }
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    let tkhd_box = build_box(b"tkhd", &tkhd);

    let mut mdhd = Vec::with_capacity(24);
    mdhd.extend_from_slice(&[0u8; 12]);
    mdhd.extend_from_slice(&sample_rate.max(1).to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0x55c4u16.to_be_bytes());
    mdhd.extend_from_slice(&0u16.to_be_bytes());
    let mdhd_box = build_box(b"mdhd", &mdhd);

    let mut hdlr = Vec::with_capacity(25 + b"SoundHandler\0".len());
    hdlr.extend_from_slice(&[0u8; 8]);
    hdlr.extend_from_slice(b"soun");
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(b"SoundHandler\0");
    let hdlr_box = build_box(b"hdlr", &hdlr);

    let smhd_box = build_box(b"smhd", &[0u8; 8]);
    let url_box = build_box(b"url ", &[0, 0, 0, 1]);
    let mut dref = Vec::with_capacity(8 + url_box.len());
    dref.extend_from_slice(&[0u8; 4]);
    dref.extend_from_slice(&1u32.to_be_bytes());
    dref.extend_from_slice(&url_box);
    let dinf_box = build_box(b"dinf", &build_box(b"dref", &dref));

    let asc = ((u16::from(obj_type) & 0x1f) << 11)
        | ((u16::from(freq_idx) & 0x0f) << 7)
        | ((u16::from(chan_cfg) & 0x0f) << 3);
    let dsi = build_esds_descriptor(0x05, &asc.to_be_bytes());
    let mut dcd_body = Vec::with_capacity(13 + dsi.len());
    dcd_body.push(0x40);
    dcd_body.push(0x15);
    dcd_body.extend_from_slice(&[0u8; 3]);
    dcd_body.extend_from_slice(&max_bitrate.to_be_bytes());
    dcd_body.extend_from_slice(&avg_bitrate.to_be_bytes());
    dcd_body.extend_from_slice(&dsi);
    let dcd = build_esds_descriptor(0x04, &dcd_body);
    let sl = build_esds_descriptor(0x06, &[0x02]);
    let mut es_body = Vec::with_capacity(3 + dcd.len() + sl.len());
    es_body.extend_from_slice(&u16::try_from(track_id).unwrap_or(2).to_be_bytes());
    es_body.push(0x00);
    es_body.extend_from_slice(&dcd);
    es_body.extend_from_slice(&sl);
    let es = build_esds_descriptor(0x03, &es_body);
    let mut esds_payload = Vec::with_capacity(4 + es.len());
    esds_payload.extend_from_slice(&[0u8; 4]);
    esds_payload.extend_from_slice(&es);
    let esds_box = build_box(b"esds", &esds_payload);

    let ch_count = match chan_cfg {
        7 => 8u16,
        c => u16::from(c.max(1)),
    };
    let mut mp4a = Vec::with_capacity(28 + esds_box.len());
    mp4a.extend_from_slice(&[0u8; 6]);
    mp4a.extend_from_slice(&1u16.to_be_bytes());
    mp4a.extend_from_slice(&[0u8; 8]);
    mp4a.extend_from_slice(&ch_count.to_be_bytes());
    mp4a.extend_from_slice(&16u16.to_be_bytes());
    mp4a.extend_from_slice(&[0u8; 4]);
    mp4a.extend_from_slice(&((sample_rate.min(65535)) << 16).to_be_bytes());
    mp4a.extend_from_slice(&esds_box);
    let mp4a_box = build_box(b"mp4a", &mp4a);

    let mut stsd = Vec::with_capacity(8 + mp4a_box.len());
    stsd.extend_from_slice(&[0u8; 4]);
    stsd.extend_from_slice(&1u32.to_be_bytes());
    stsd.extend_from_slice(&mp4a_box);
    let stsd_box = build_box(b"stsd", &stsd);
    let stts_box = build_box(b"stts", &[0u8; 8]);
    let stsc_box = build_box(b"stsc", &[0u8; 8]);
    let stsz_box = build_box(b"stsz", &[0u8; 12]);
    let stco_box = build_box(b"stco", &[0u8; 8]);

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&stsd_box);
    stbl_payload.extend_from_slice(&stts_box);
    stbl_payload.extend_from_slice(&stsc_box);
    stbl_payload.extend_from_slice(&stsz_box);
    stbl_payload.extend_from_slice(&stco_box);
    let stbl_box = build_box(b"stbl", &stbl_payload);

    let mut minf_payload = Vec::new();
    minf_payload.extend_from_slice(&smhd_box);
    minf_payload.extend_from_slice(&dinf_box);
    minf_payload.extend_from_slice(&stbl_box);
    let minf_box = build_box(b"minf", &minf_payload);

    let mut mdia_payload = Vec::new();
    mdia_payload.extend_from_slice(&mdhd_box);
    mdia_payload.extend_from_slice(&hdlr_box);
    mdia_payload.extend_from_slice(&minf_box);
    let mdia_box = build_box(b"mdia", &mdia_payload);

    let mut trak_payload = Vec::with_capacity(tkhd_box.len() + mdia_box.len() + 64);
    trak_payload.extend_from_slice(&tkhd_box);
    if !spec.elst_entries.is_empty() {
        let edts_box = build_box(b"edts", &build_elst_box(&spec.elst_entries));
        trak_payload.extend_from_slice(&edts_box);
    }
    trak_payload.extend_from_slice(&mdia_box);
    build_box(b"trak", &trak_payload)
}

fn build_aac_trex_box(track_id: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(24);
    p.extend_from_slice(&[0u8; 4]);
    p.extend_from_slice(&track_id.to_be_bytes());
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&1024u32.to_be_bytes());
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(&0x0200_0000u32.to_be_bytes());
    build_box(b"trex", &p)
}

fn build_adts_moof_box(
    seq_num: u32,
    track_id: u32,
    decode_time: u64,
    sample_sizes: &[u32],
    sample_durations: &[u32],
) -> io::Result<Vec<u8>> {
    let mut mfhd = Vec::with_capacity(8);
    mfhd.extend_from_slice(&[0u8; 4]);
    mfhd.extend_from_slice(&seq_num.to_be_bytes());
    let mfhd_box = build_box(b"mfhd", &mfhd);

    let mut tfhd = Vec::with_capacity(8);
    tfhd.extend_from_slice(&[0x00, 0x02, 0x00, 0x00]);
    tfhd.extend_from_slice(&track_id.to_be_bytes());
    let tfhd_box = build_box(b"tfhd", &tfhd);

    let mut tfdt = Vec::with_capacity(12);
    tfdt.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
    tfdt.extend_from_slice(&decode_time.to_be_bytes());
    let tfdt_box = build_box(b"tfdt", &tfdt);

    let sample_count = u32::try_from(sample_sizes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "too many AAC samples"))?;
    let custom_durs = sample_durations.len() == sample_sizes.len()
        && sample_durations.iter().any(|&d| d != 1024);
    let mut trun = Vec::with_capacity(
        12 + sample_sizes.len() * if custom_durs { 8 } else { 4 },
    );
    trun.extend_from_slice(if custom_durs {
        &[0x00, 0x00, 0x03, 0x01]
    } else {
        &[0x00, 0x00, 0x02, 0x01]
    });
    trun.extend_from_slice(&sample_count.to_be_bytes());
    let placeholder_off_pos = trun.len();
    trun.extend_from_slice(&0i32.to_be_bytes());
    for (idx, &sz) in sample_sizes.iter().enumerate() {
        if custom_durs {
            trun.extend_from_slice(&sample_durations[idx].to_be_bytes());
        }
        trun.extend_from_slice(&sz.to_be_bytes());
    }
    let trun_box = build_box(b"trun", &trun);

    let mut traf_payload = Vec::with_capacity(tfhd_box.len() + tfdt_box.len() + trun_box.len());
    traf_payload.extend_from_slice(&tfhd_box);
    traf_payload.extend_from_slice(&tfdt_box);
    traf_payload.extend_from_slice(&trun_box);
    let traf_box = build_box(b"traf", &traf_payload);

    let moof_len = 8 + mfhd_box.len() + traf_box.len();
    let data_off = i32::try_from(moof_len + 8)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "AAC moof too large"))?;

    let mut moof_payload = Vec::with_capacity(mfhd_box.len() + traf_box.len());
    moof_payload.extend_from_slice(&mfhd_box);
    moof_payload.extend_from_slice(&traf_box);
    let mut moof = build_box(b"moof", &moof_payload);
    let off_in_moof = 8 + mfhd_box.len() + 8 + tfhd_box.len() + tfdt_box.len() + 8 + placeholder_off_pos;
    moof[off_in_moof..off_in_moof + 4].copy_from_slice(&data_off.to_be_bytes());
    Ok(moof)
}

pub fn mux_fmp4_video_with_adts_audio(
    v_init: &Path,
    v_segs: &[PathBuf],
    a_segs: &[PathBuf],
    dst_mp4: &Path,
    duration_secs: Option<u64>,
) -> io::Result<()> {
    mux_fmp4_video_with_adts_audio_cancellable(
        v_init,
        v_segs,
        a_segs,
        dst_mp4,
        duration_secs,
        None,
    )
}

pub fn mux_fmp4_video_with_adts_audio_cancellable(
    v_init: &Path,
    v_segs: &[PathBuf],
    a_segs: &[PathBuf],
    dst_mp4: &Path,
    duration_secs: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    if v_segs.is_empty() || a_segs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing video or audio segments",
        ));
    }
    let (v_ftyp, v_moov) = read_init_ftyp_and_moov(v_init)?;
    let v_track = select_track(&v_moov, b"vide");

    let mut v_frags = Vec::with_capacity(v_segs.len());
    let mut v_running = 0u64;
    for (idx, seg) in v_segs.iter().enumerate() {
        let mut part = scan_fragment_file(
            seg,
            TrackKind::Video,
            idx,
            v_track.mdhd_timescale,
            v_track.trex_default_duration,
            &mut v_running,
            cancel,
        )?;
        v_frags.append(&mut part);
    }
    if v_frags.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no video fragments found",
        ));
    }

    let first_adts = parse_adts_segment(&a_segs[0])?;
    let a_timescale = first_adts.sample_rate;
    let v_tfdt0 = v_frags[0].decode_time;
    let v_start_in_a = convert_duration(v_tfdt0, v_track.mdhd_timescale, a_timescale);
    let a_tfdt0 = match first_adts.pts_90k {
        Some(a_pts0_90k) if v_tfdt0 > 0 || a_pts0_90k <= 90_000 * 60 => {
            convert_duration(a_pts0_90k, 90_000, a_timescale)
        }
        Some(_) => 0,
        None => v_start_in_a,
    };

    let mut a_meta: Vec<(usize, u64, u64)> = Vec::with_capacity(a_segs.len());
    let mut a_running_samples = a_tfdt0;
    let mut a_total_samples = 0u64;
    let mut total_a_bytes = 0u64;
    for (idx, seg) in a_segs.iter().enumerate() {
        check_cancelled(cancel)?;
        let (dur_samples, payload_len) = if idx == 0 {
            (
                first_adts.total_samples,
                first_adts.mdat_payload.len() as u64,
            )
        } else {
            let p = parse_adts_segment(seg)?;
            (p.total_samples, p.mdat_payload.len() as u64)
        };
        a_meta.push((idx, a_running_samples, dur_samples));
        a_running_samples = a_running_samples.saturating_add(dur_samples);
        a_total_samples = a_total_samples.saturating_add(dur_samples);
        total_a_bytes = total_a_bytes.saturating_add(payload_len);
    }

    let existing_v_dur = v_moov.mehd_duration.unwrap_or(v_moov.mvhd_duration);
    let a_total_mvhd = convert_duration(a_total_samples, a_timescale, v_moov.mvhd_timescale);
    let v_total_ticks: u64 = v_frags.iter().map(|f| f.duration).sum();
    let v_total_mvhd = convert_duration(v_total_ticks, v_track.mdhd_timescale, v_moov.mvhd_timescale);
    let hint_mvhd = duration_secs
        .map(|s| s.saturating_mul(u64::from(v_moov.mvhd_timescale.max(1))))
        .unwrap_or(0);
    let mvhd_dur = v_total_mvhd.max(a_total_mvhd).max(hint_mvhd).max(existing_v_dur);

    let total_secs_f = (a_total_samples as f64) / f64::from(a_timescale.max(1));
    let avg_bitrate = if total_secs_f > 0.01 {
        ((total_a_bytes as f64 * 8.0) / total_secs_f)
            .clamp(32_000.0, 1_000_000.0)
            .round() as u32
    } else {
        128_000
    };

    let elst_entries = if let Some(v_elst_mt) = extract_trak_elst_media_time(&v_track.trak_box) {
        let v_elst_in_a = convert_duration(v_elst_mt as u64, v_track.mdhd_timescale, a_timescale);
        if a_tfdt0 > v_elst_in_a {
            let lead_gap_mvhd = convert_duration(
                a_tfdt0 - v_elst_in_a,
                a_timescale,
                v_moov.mvhd_timescale,
            );
            let mut entries = Vec::with_capacity(2);
            if lead_gap_mvhd > 0 {
                entries.push((lead_gap_mvhd, -1));
            }
            entries.push((a_total_mvhd, i64::try_from(a_tfdt0).unwrap_or(i64::MAX)));
            entries
        } else {
            vec![(
                a_total_mvhd,
                i64::try_from(v_elst_in_a).unwrap_or(i64::MAX),
            )]
        }
    } else {
        Vec::new()
    };

    let mvhd_box = build_updated_mvhd(&v_moov.mvhd_payload, mvhd_dur, 3)?;
    let tkhd_dur = (mvhd_dur > 0).then_some(mvhd_dur);
    let v_trak = patch_trak_box(&v_track.trak_box, 1, tkhd_dur, None)?;
    let a_trak = build_aac_trak_box(&AacTrackSpec {
        track_id: 2,
        sample_rate: a_timescale,
        obj_type: first_adts.obj_type,
        freq_idx: first_adts.freq_idx,
        chan_cfg: first_adts.chan_cfg,
        mvhd_duration: mvhd_dur,
        avg_bitrate,
        max_bitrate: avg_bitrate.saturating_mul(2),
        elst_entries,
    });
    let mut mvex_payload = Vec::new();
    if mvhd_dur > 0 {
        mvex_payload.extend_from_slice(&build_mehd_box(mvhd_dur));
    }
    let v_trex = match &v_track.trex_box {
        Some(t) => patch_trex_box(t, 1)?,
        None => build_trex_box(1),
    };
    let a_trex = build_aac_trex_box(2);
    mvex_payload.extend_from_slice(&v_trex);
    mvex_payload.extend_from_slice(&a_trex);
    let mvex_box = build_box(b"mvex", &mvex_payload);

    let mut moov_payload =
        Vec::with_capacity(mvhd_box.len() + v_trak.len() + a_trak.len() + mvex_box.len());
    moov_payload.extend_from_slice(&mvhd_box);
    moov_payload.extend_from_slice(&v_trak);
    moov_payload.extend_from_slice(&a_trak);
    moov_payload.extend_from_slice(&mvex_box);
    let moov_box = build_box(b"moov", &moov_payload);
    let ftyp_box = v_ftyp.unwrap_or_else(build_default_ftyp);

    let mut a_frags: Vec<FragmentRef> = Vec::with_capacity(a_meta.len());
    for &(idx, decode_time, duration) in &a_meta {
        a_frags.push(FragmentRef {
            kind: TrackKind::Audio,
            file_idx: idx,
            moof_offset: 0,
            moof_len: 0,
            mdat_offset: 0,
            mdat_len: 0,
            decode_time,
            duration,
            timescale: a_timescale,
        });
    }
    let mut all_frags = Vec::with_capacity(v_frags.len() + a_frags.len());
    all_frags.append(&mut v_frags);
    all_frags.append(&mut a_frags);
    all_frags.sort_by(compare_fragments);

    let res = (|| -> io::Result<()> {
        let out_file = File::create(dst_mp4)?;
        let mut writer = BufWriter::new(out_file);
        writer.write_all(&ftyp_box)?;
        writer.write_all(&moov_box)?;
        let mut out_pos = (ftyp_box.len() + moov_box.len()) as u64;

        let mut cached_v: Option<(usize, BufReader<File>)> = None;
        let mut v_entries = Vec::new();
        let mut a_entries = Vec::new();

        for (idx, frag) in all_frags.iter().enumerate() {
            check_cancelled(cancel)?;
            let seq_num = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            match frag.kind {
                TrackKind::Video => {
                    let reader = open_or_reuse_track_reader(&mut cached_v, v_segs, frag.file_idx)?;
                    reader.seek(SeekFrom::Start(frag.moof_offset))?;
                    let moof_len_usize = usize::try_from(frag.moof_len).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "moof box too large")
                    })?;
                    let mut moof_buf = vec![0u8; moof_len_usize];
                    reader.read_exact(&mut moof_buf)?;
                    patch_moof_in_place(
                        &mut moof_buf,
                        &MoofPatchOptions {
                            sequence_number: seq_num,
                            track_id_override: Some(1),
                            track_id_map: &[],
                            orig_moof_offset: frag.moof_offset,
                            orig_moof_len: frag.moof_len,
                            orig_mdat_offset: frag.mdat_offset,
                            output_moof_offset: out_pos,
                        },
                    )?;
                    v_entries.push(TfraEntry {
                        time: frag.decode_time,
                        moof_offset: out_pos,
                        traf_number: 1,
                        trun_number: 1,
                        sample_number: 1,
                    });
                    writer.write_all(&moof_buf)?;
                    out_pos = out_pos.saturating_add(frag.moof_len);
                    reader.seek(SeekFrom::Start(frag.mdat_offset))?;
                    stream_copy_exact(reader, &mut writer, frag.mdat_len, cancel)?;
                    out_pos = out_pos.saturating_add(frag.mdat_len);
                }
                TrackKind::Audio => {
                    let parsed = parse_adts_segment(&a_segs[frag.file_idx])?;
                    let moof_buf = build_adts_moof_box(
                        seq_num,
                        2,
                        frag.decode_time,
                        &parsed.sample_sizes,
                        &parsed.sample_durations,
                    )?;
                    let mdat_box = build_box(b"mdat", &parsed.mdat_payload);
                    a_entries.push(TfraEntry {
                        time: frag.decode_time,
                        moof_offset: out_pos,
                        traf_number: 1,
                        trun_number: 1,
                        sample_number: 1,
                    });
                    writer.write_all(&moof_buf)?;
                    writer.write_all(&mdat_box)?;
                    out_pos = out_pos
                        .saturating_add(moof_buf.len() as u64)
                        .saturating_add(mdat_box.len() as u64);
                }
            }
        }

        if let Some(mfra_box) = build_mfra_box(&[(1, v_entries), (2, a_entries)]) {
            writer.write_all(&mfra_box)?;
        }
        writer.flush()?;
        Ok(())
    })();

    if res.is_err() {
        let _ = std::fs::remove_file(dst_mp4);
    }
    res
}

pub fn finalize_fmp4_audio(
    a_init: &Path,
    a_segs: &[PathBuf],
    dst_m4a: &Path,
    duration_secs: Option<u64>,
) -> io::Result<()> {
    finalize_fmp4_audio_cancellable(a_init, a_segs, dst_m4a, duration_secs, None)
}

pub fn finalize_fmp4_audio_cancellable(
    a_init: &Path,
    a_segs: &[PathBuf],
    dst_m4a: &Path,
    duration_secs: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    if a_segs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing audio fMP4 segments",
        ));
    }

    let (a_ftyp, a_moov) = read_init_ftyp_and_moov(a_init)?;
    let track = select_track(&a_moov, b"soun");
    let track_id = track.orig_track_id.max(1);

    let mut frags = Vec::with_capacity(a_segs.len());
    let mut running = 0u64;
    for (idx, seg) in a_segs.iter().enumerate() {
        let mut part = scan_fragment_file(
            seg,
            TrackKind::Audio,
            idx,
            track.mdhd_timescale,
            track.trex_default_duration,
            &mut running,
            cancel,
        )?;
        frags.append(&mut part);
    }

    if frags.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no moof/mdat fragments found in audio segments",
        ));
    }

    let existing_dur = a_moov.mehd_duration.unwrap_or(a_moov.mvhd_duration);
    let mvhd_dur = compute_total_mvhd_duration(
        &[],
        1,
        &frags,
        track.mdhd_timescale,
        a_moov.mvhd_timescale,
        duration_secs,
        existing_dur,
    );

    let ftyp_box = a_ftyp.unwrap_or_else(build_default_ftyp);
    let moov_box = build_single_track_moov(&a_moov, track, track_id, mvhd_dur)?;
    let earliest_pts = frags.first().map(|f| f.decode_time).unwrap_or(0);
    let sidx_box = build_sidx_box(track_id, track.mdhd_timescale, earliest_pts, &frags)?;

    let res = (|| -> io::Result<()> {
        check_cancelled(cancel)?;
        let out_file = File::create(dst_m4a)?;
        let mut writer = BufWriter::new(out_file);
        writer.write_all(&ftyp_box)?;
        writer.write_all(&moov_box)?;
        let mut out_pos = (ftyp_box.len() + moov_box.len()) as u64;
        if let Some(sidx) = &sidx_box {
            writer.write_all(sidx)?;
            out_pos = out_pos.saturating_add(sidx.len() as u64);
        }

        let mut a_entries = Vec::with_capacity(frags.len());
        let mut last_idx: Option<usize> = None;
        let mut cached: Option<BufReader<File>> = None;
        for (idx, frag) in frags.iter().enumerate() {
            check_cancelled(cancel)?;
            let seq_num = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            if last_idx != Some(frag.file_idx) {
                cached = Some(BufReader::new(File::open(&a_segs[frag.file_idx])?));
                last_idx = Some(frag.file_idx);
            }
            let reader = cached
                .as_mut()
                .ok_or_else(|| io::Error::other("missing audio segment reader"))?;

            reader.seek(SeekFrom::Start(frag.moof_offset))?;
            let moof_len_usize = usize::try_from(frag.moof_len)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "moof box too large"))?;
            let mut moof_buf = vec![0u8; moof_len_usize];
            reader.read_exact(&mut moof_buf)?;
            patch_moof_in_place(
                &mut moof_buf,
                &MoofPatchOptions {
                    sequence_number: seq_num,
                    track_id_override: Some(track_id),
                    track_id_map: &[],
                    orig_moof_offset: frag.moof_offset,
                    orig_moof_len: frag.moof_len,
                    orig_mdat_offset: frag.mdat_offset,
                    output_moof_offset: out_pos,
                },
            )?;
            a_entries.push(TfraEntry {
                time: frag.decode_time,
                moof_offset: out_pos,
                traf_number: 1,
                trun_number: 1,
                sample_number: 1,
            });
            writer.write_all(&moof_buf)?;
            out_pos = out_pos.saturating_add(frag.moof_len);

            reader.seek(SeekFrom::Start(frag.mdat_offset))?;
            stream_copy_exact(reader, &mut writer, frag.mdat_len, cancel)?;
            out_pos = out_pos.saturating_add(frag.mdat_len);
        }

        check_cancelled(cancel)?;
        if let Some(mfra_box) = build_mfra_box(&[(track_id, a_entries)]) {
            writer.write_all(&mfra_box)?;
        }

        writer.flush()?;
        Ok(())
    })();

    if res.is_err() {
        let _ = std::fs::remove_file(dst_m4a);
    }
    res
}

struct MultiTrackTraf {
    track_id: u32,
    decode_time: Option<u64>,
    duration: u64,
}

struct MultiTrackFragmentRef {
    file_idx: usize,
    moof_offset: u64,
    moof_len: u64,
    mdat_offset: u64,
    mdat_len: u64,
    trafs: Vec<(u32, u64)>,
}

fn inspect_moof_trafs(moof_bytes: &[u8], tracks: &[TrackMeta]) -> io::Result<Vec<MultiTrackTraf>> {
    let span = parse_box_span(moof_bytes, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid moof box"))?;
    if &span.fourcc != b"moof" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected moof box",
        ));
    }
    let payload = span.payload(moof_bytes);
    let children = scan_boxes(payload)?;
    let default_tid = tracks.first().map(|t| t.orig_track_id).unwrap_or(1);
    let mut trafs = Vec::new();

    for child in children {
        if &child.fourcc != b"traf" {
            continue;
        }
        let tp = child.payload(payload);
        let tchildren = scan_boxes(tp)?;
        let mut track_id = default_tid;
        let mut tfhd_default_dur: Option<u32> = None;
        let mut decode_time: Option<u64> = None;

        for tc in &tchildren {
            let tcp = tc.payload(tp);
            if &tc.fourcc == b"tfhd" && tcp.len() >= 8 {
                if let Some(tid) = read_u32_be(&tcp[4..8]) {
                    track_id = tid;
                }
                let flags = u32::from_be_bytes([0, tcp[1], tcp[2], tcp[3]]);
                let mut cur = 8usize;
                if flags & 0x00_0001 != 0 {
                    cur += 8;
                }
                if flags & 0x00_0002 != 0 {
                    cur += 4;
                }
                if flags & 0x00_0008 != 0
                    && let Some(d) = tcp.get(cur..cur + 4).and_then(read_u32_be)
                {
                    tfhd_default_dur = Some(d);
                }
            } else if &tc.fourcc == b"tfdt" && !tcp.is_empty() && decode_time.is_none() {
                decode_time = match tcp[0] {
                    0 => tcp.get(4..8).and_then(read_u32_be).map(u64::from),
                    1 => tcp.get(4..12).and_then(read_u64_be),
                    _ => None,
                };
            }
        }

        let trex_default_dur = tracks
            .iter()
            .find(|t| t.orig_track_id == track_id)
            .map(|t| t.trex_default_duration)
            .unwrap_or(0);
        let fallback_dur = tfhd_default_dur.unwrap_or(trex_default_dur);
        let mut total_dur = 0u64;

        for tc in tchildren {
            if &tc.fourcc != b"trun" {
                continue;
            }
            let trp = tc.payload(tp);
            if trp.len() < 8 {
                continue;
            }
            let flags = u32::from_be_bytes([0, trp[1], trp[2], trp[3]]);
            let sample_count = read_u32_be(&trp[4..8]).unwrap_or(0);
            let mut cur = 8usize;
            if flags & 0x00_0001 != 0 {
                cur += 4;
            }
            if flags & 0x00_0004 != 0 {
                cur += 4;
            }
            let has_dur = flags & 0x00_0100 != 0;
            let has_size = flags & 0x00_0200 != 0;
            let has_flags = flags & 0x00_0400 != 0;
            let has_cto = flags & 0x00_0800 != 0;
            if has_dur {
                let entry_size = (usize::from(has_dur)
                    + usize::from(has_size)
                    + usize::from(has_flags)
                    + usize::from(has_cto))
                    * 4;
                for _ in 0..sample_count {
                    if cur + entry_size > trp.len() {
                        break;
                    }
                    if let Some(d) = read_u32_be(&trp[cur..cur + 4]) {
                        total_dur = total_dur.saturating_add(u64::from(d));
                    }
                    cur += entry_size;
                }
            } else {
                total_dur = total_dur
                    .saturating_add(u64::from(sample_count) * u64::from(fallback_dur));
            }
        }

        trafs.push(MultiTrackTraf {
            track_id,
            decode_time,
            duration: total_dur,
        });
    }

    Ok(trafs)
}

fn scan_multi_track_fragment_file(
    path: &Path,
    file_idx: usize,
    tracks: &[TrackMeta],
    running_by_track: &mut Vec<(u32, u64)>,
    total_dur_by_track: &mut Vec<(u32, u64)>,
    cancel: Option<&AtomicBool>,
) -> io::Result<Vec<MultiTrackFragmentRef>> {
    check_cancelled(cancel)?;
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut frags = Vec::new();
    let mut pending_moof: Option<(u64, u64, Vec<MultiTrackTraf>)> = None;

    while let Some(hdr) = read_stream_box_header(&mut reader, file_len)? {
        check_cancelled(cancel)?;
        let body_len = hdr.total_size - hdr.header_len;
        if &hdr.fourcc == b"moof" {
            if let Some(prev) = pending_moof.take() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("moof at {} missing mdat", prev.0),
                ));
            }
            let mut moof_buf = vec![0u8; usize::try_from(hdr.total_size).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "moof box too large")
            })?];
            reader.seek(SeekFrom::Start(hdr.offset))?;
            reader.read_exact(&mut moof_buf)?;
            let trafs = inspect_moof_trafs(&moof_buf, tracks)?;
            pending_moof = Some((hdr.offset, hdr.total_size, trafs));
        } else if &hdr.fourcc == b"mdat" {
            if let Some((moof_offset, moof_len, trafs)) = pending_moof.take() {
                let mut traf_times = Vec::with_capacity(trafs.len());
                for traf in trafs {
                    let running = if let Some((_, r)) =
                        running_by_track.iter_mut().find(|(id, _)| *id == traf.track_id)
                    {
                        r
                    } else {
                        running_by_track.push((traf.track_id, 0));
                        &mut running_by_track.last_mut().expect("pushed").1
                    };
                    let dt = traf.decode_time.unwrap_or(*running);
                    *running = dt.saturating_add(traf.duration);
                    if let Some((_, tot)) =
                        total_dur_by_track.iter_mut().find(|(id, _)| *id == traf.track_id)
                    {
                        *tot = tot.saturating_add(traf.duration);
                    } else {
                        total_dur_by_track.push((traf.track_id, traf.duration));
                    }
                    traf_times.push((traf.track_id, dt));
                }
                frags.push(MultiTrackFragmentRef {
                    file_idx,
                    moof_offset,
                    moof_len,
                    mdat_offset: hdr.offset,
                    mdat_len: hdr.total_size,
                    trafs: traf_times,
                });
            }
            reader.seek(SeekFrom::Current(body_len as i64))?;
        } else {
            reader.seek(SeekFrom::Current(body_len as i64))?;
        }
    }

    if pending_moof.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trailing moof without mdat",
        ));
    }
    Ok(frags)
}

fn build_multi_track_moov(
    moov: &MoovParsed,
    track_ids: &[u32],
    mvhd_duration: u64,
) -> io::Result<Vec<u8>> {
    let next_track_id = track_ids.iter().copied().max().unwrap_or(1).saturating_add(1);
    let mvhd_box = build_updated_mvhd(&moov.mvhd_payload, mvhd_duration, next_track_id)?;
    let tkhd_dur = (mvhd_duration > 0).then_some(mvhd_duration);

    let mut moov_payload = Vec::new();
    moov_payload.extend_from_slice(&mvhd_box);

    let mut mvex_payload = Vec::new();
    if mvhd_duration > 0 {
        mvex_payload.extend_from_slice(&build_mehd_box(mvhd_duration));
    }

    for ((track, _), &new_tid) in moov.tracks.iter().zip(track_ids.iter()) {
        let trak_box = patch_trak_box(&track.trak_box, new_tid, tkhd_dur, None)?;
        moov_payload.extend_from_slice(&trak_box);
        let trex_box = match &track.trex_box {
            Some(t) => patch_trex_box(t, new_tid)?,
            None => build_trex_box(new_tid),
        };
        mvex_payload.extend_from_slice(&trex_box);
    }

    let mvex_box = build_box(b"mvex", &mvex_payload);
    moov_payload.extend_from_slice(&mvex_box);
    Ok(build_box(b"moov", &moov_payload))
}

pub fn finalize_fmp4_single_or_muxed(
    init_path: &Path,
    seg_paths: &[PathBuf],
    out_path: &Path,
) -> io::Result<()> {
    finalize_fmp4_single_or_muxed_cancellable(init_path, seg_paths, out_path, None, None)
}

pub fn finalize_fmp4_single_or_muxed_cancellable(
    init_path: &Path,
    seg_paths: &[PathBuf],
    out_path: &Path,
    duration_secs: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    if seg_paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing fMP4 segments",
        ));
    }

    let (ftyp, moov) = read_init_ftyp_and_moov(init_path)?;
    let track_metas: Vec<TrackMeta> = moov.tracks.iter().map(|(m, _)| m.clone()).collect();

    let mut assigned_ids = Vec::with_capacity(track_metas.len());
    let mut track_id_map = Vec::with_capacity(track_metas.len());
    let mut next_free = track_metas
        .iter()
        .map(|t| t.orig_track_id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    for t in &track_metas {
        let tid = if t.orig_track_id > 0 && !assigned_ids.contains(&t.orig_track_id) {
            t.orig_track_id
        } else {
            while assigned_ids.contains(&next_free) || next_free == 0 {
                next_free = next_free.saturating_add(1);
            }
            let picked = next_free;
            next_free = next_free.saturating_add(1);
            picked
        };
        assigned_ids.push(tid);
        if tid != t.orig_track_id {
            track_id_map.push((t.orig_track_id, tid));
        }
    }

    let mut frags = Vec::with_capacity(seg_paths.len());
    let mut running_by_track = Vec::new();
    let mut total_dur_by_track = Vec::new();
    for (idx, seg) in seg_paths.iter().enumerate() {
        let mut part = scan_multi_track_fragment_file(
            seg,
            idx,
            &track_metas,
            &mut running_by_track,
            &mut total_dur_by_track,
            cancel,
        )?;
        frags.append(&mut part);
    }

    if frags.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no moof/mdat fragments found in fMP4 segments",
        ));
    }

    let mut computed_mvhd_dur = 0u64;
    for t in &track_metas {
        let dur_sum = total_dur_by_track
            .iter()
            .find(|(id, _)| *id == t.orig_track_id)
            .map(|(_, d)| *d)
            .unwrap_or(0);
        let in_mvhd = convert_duration(dur_sum, t.mdhd_timescale, moov.mvhd_timescale);
        computed_mvhd_dur = computed_mvhd_dur.max(in_mvhd);
    }
    let mvhd_dur = if computed_mvhd_dur > 0 {
        computed_mvhd_dur
    } else if let Some(secs) = duration_secs.filter(|&s| s > 0) {
        secs.saturating_mul(u64::from(moov.mvhd_timescale.max(1)))
    } else {
        moov.mehd_duration.unwrap_or(moov.mvhd_duration)
    };

    let ftyp_box = ftyp.unwrap_or_else(build_default_ftyp);
    let moov_box = build_multi_track_moov(&moov, &assigned_ids, mvhd_dur)?;

    let res = (|| -> io::Result<()> {
        check_cancelled(cancel)?;
        let out_file = File::create(out_path)?;
        let mut writer = BufWriter::new(out_file);
        writer.write_all(&ftyp_box)?;
        writer.write_all(&moov_box)?;
        let mut out_pos = (ftyp_box.len() + moov_box.len()) as u64;

        let mut tfra_by_track: Vec<(u32, Vec<TfraEntry>)> =
            assigned_ids.iter().map(|&id| (id, Vec::new())).collect();
        let mut cached: Option<(usize, BufReader<File>)> = None;

        for (idx, frag) in frags.iter().enumerate() {
            check_cancelled(cancel)?;
            let seq_num = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            let reader = open_or_reuse_track_reader(&mut cached, seg_paths, frag.file_idx)?;

            reader.seek(SeekFrom::Start(frag.moof_offset))?;
            let moof_len_usize = usize::try_from(frag.moof_len)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "moof box too large"))?;
            let mut moof_buf = vec![0u8; moof_len_usize];
            reader.read_exact(&mut moof_buf)?;
            patch_moof_in_place(
                &mut moof_buf,
                &MoofPatchOptions {
                    sequence_number: seq_num,
                    track_id_override: None,
                    track_id_map: &track_id_map,
                    orig_moof_offset: frag.moof_offset,
                    orig_moof_len: frag.moof_len,
                    orig_mdat_offset: frag.mdat_offset,
                    output_moof_offset: out_pos,
                },
            )?;

            for (traf_idx, &(orig_tid, dt)) in frag.trafs.iter().enumerate() {
                let mapped_tid = track_id_map
                    .iter()
                    .find(|(from, _)| *from == orig_tid)
                    .map(|(_, to)| *to)
                    .unwrap_or(orig_tid);
                if let Some((_, entries)) =
                    tfra_by_track.iter_mut().find(|(id, _)| *id == mapped_tid)
                {
                    entries.push(TfraEntry {
                        time: dt,
                        moof_offset: out_pos,
                        traf_number: u8::try_from(traf_idx + 1).unwrap_or(u8::MAX),
                        trun_number: 1,
                        sample_number: 1,
                    });
                }
            }

            writer.write_all(&moof_buf)?;
            out_pos = out_pos.saturating_add(frag.moof_len);

            reader.seek(SeekFrom::Start(frag.mdat_offset))?;
            stream_copy_exact(reader, &mut writer, frag.mdat_len, cancel)?;
            out_pos = out_pos.saturating_add(frag.mdat_len);
        }

        check_cancelled(cancel)?;
        if let Some(mfra_box) = build_mfra_box(&tfra_by_track) {
            writer.write_all(&mfra_box)?;
        }

        writer.flush()?;
        Ok(())
    })();

    if res.is_err() {
        let _ = std::fs::remove_file(out_path);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TempDir;

    fn make_ftyp() -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(b"iso5");
        p.extend_from_slice(&0x200u32.to_be_bytes());
        p.extend_from_slice(b"iso5");
        p.extend_from_slice(b"dash");
        build_box(b"ftyp", &p)
    }

    fn make_mvhd_v0(timescale: u32, duration: u32, next_track_id: u32) -> Vec<u8> {
        let mut p = vec![0u8; 100];
        p[12..16].copy_from_slice(&timescale.to_be_bytes());
        p[16..20].copy_from_slice(&duration.to_be_bytes());
        p[96..100].copy_from_slice(&next_track_id.to_be_bytes());
        build_box(b"mvhd", &p)
    }

    fn make_tkhd_v0(track_id: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 84];
        p[3] = 0x07;
        p[12..16].copy_from_slice(&track_id.to_be_bytes());
        p[20..24].copy_from_slice(&duration.to_be_bytes());
        build_box(b"tkhd", &p)
    }

    fn make_mdhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 24];
        p[12..16].copy_from_slice(&timescale.to_be_bytes());
        p[16..20].copy_from_slice(&duration.to_be_bytes());
        build_box(b"mdhd", &p)
    }

    fn make_hdlr(handler: &[u8; 4]) -> Vec<u8> {
        let mut p = vec![0u8; 25];
        p[8..12].copy_from_slice(handler);
        build_box(b"hdlr", &p)
    }

    fn make_trex(track_id: u32, default_sample_duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 24];
        p[4..8].copy_from_slice(&track_id.to_be_bytes());
        p[8..12].copy_from_slice(&1u32.to_be_bytes());
        p[12..16].copy_from_slice(&default_sample_duration.to_be_bytes());
        build_box(b"trex", &p)
    }

    fn make_mehd_v0(duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p[4..8].copy_from_slice(&duration.to_be_bytes());
        build_box(b"mehd", &p)
    }

    fn make_init_segment(
        track_id: u32,
        handler: &[u8; 4],
        mvhd_ts: u32,
        mdhd_ts: u32,
        trex_def_dur: u32,
    ) -> Vec<u8> {
        let ftyp = make_ftyp();
        let mvhd = make_mvhd_v0(mvhd_ts, 0, track_id + 1);
        let tkhd = make_tkhd_v0(track_id, 0);
        let mdhd = make_mdhd_v0(mdhd_ts, 0);
        let hdlr = make_hdlr(handler);
        let minf = build_box(b"minf", &[]);
        let mut mdia_p = Vec::new();
        mdia_p.extend_from_slice(&mdhd);
        mdia_p.extend_from_slice(&hdlr);
        mdia_p.extend_from_slice(&minf);
        let mdia = build_box(b"mdia", &mdia_p);
        let mut trak_p = Vec::new();
        trak_p.extend_from_slice(&tkhd);
        trak_p.extend_from_slice(&mdia);
        let trak = build_box(b"trak", &trak_p);

        let mehd = make_mehd_v0(0);
        let trex = make_trex(track_id, trex_def_dur);
        let mut mvex_p = Vec::new();
        mvex_p.extend_from_slice(&mehd);
        mvex_p.extend_from_slice(&trex);
        let mvex = build_box(b"mvex", &mvex_p);

        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&trak);
        moov_p.extend_from_slice(&mvex);
        let moov = build_box(b"moov", &moov_p);

        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out
    }

    fn make_fragment(
        seq: u32,
        track_id: u32,
        tfdt_val: u64,
        sample_durations: &[u32],
        payload_bytes: &[u8],
    ) -> Vec<u8> {
        let mut mfhd_p = vec![0u8; 8];
        mfhd_p[4..8].copy_from_slice(&seq.to_be_bytes());
        let mfhd = build_box(b"mfhd", &mfhd_p);

        let mut tfhd_p = vec![0u8; 8];
        tfhd_p[1..4].copy_from_slice(&[0x02, 0x00, 0x00]);
        tfhd_p[4..8].copy_from_slice(&track_id.to_be_bytes());
        let tfhd = build_box(b"tfhd", &tfhd_p);

        let mut tfdt_p = vec![0u8; 12];
        tfdt_p[0] = 1;
        tfdt_p[4..12].copy_from_slice(&tfdt_val.to_be_bytes());
        let tfdt = build_box(b"tfdt", &tfdt_p);

        let mut trun_p = Vec::with_capacity(12 + sample_durations.len() * 8);
        trun_p.push(0);
        trun_p.extend_from_slice(&[0x00, 0x03, 0x01]);
        trun_p.extend_from_slice(&(sample_durations.len() as u32).to_be_bytes());
        let data_offset_pos = trun_p.len();
        trun_p.extend_from_slice(&0i32.to_be_bytes());
        let per_sample_size = (payload_bytes.len() / sample_durations.len().max(1)) as u32;
        for &d in sample_durations {
            trun_p.extend_from_slice(&d.to_be_bytes());
            trun_p.extend_from_slice(&per_sample_size.to_be_bytes());
        }
        let trun = build_box(b"trun", &trun_p);

        let mut traf_p = Vec::new();
        traf_p.extend_from_slice(&tfhd);
        traf_p.extend_from_slice(&tfdt);
        traf_p.extend_from_slice(&trun);
        let traf = build_box(b"traf", &traf_p);

        let moof_len = 8 + mfhd.len() + traf.len();
        let data_offset = (moof_len + 8) as i32;
        let mut moof_p = Vec::new();
        moof_p.extend_from_slice(&mfhd);
        moof_p.extend_from_slice(&traf);
        let mut moof = build_box(b"moof", &moof_p);
        let trun_offset_in_moof =
            8 + mfhd.len() + 8 + tfhd.len() + tfdt.len() + 8 + data_offset_pos;
        moof[trun_offset_in_moof..trun_offset_in_moof + 4]
            .copy_from_slice(&data_offset.to_be_bytes());

        let mdat = build_box(b"mdat", payload_bytes);
        let mut out = Vec::with_capacity(moof.len() + mdat.len());
        out.extend_from_slice(&moof);
        out.extend_from_slice(&mdat);
        out
    }

    #[test]
    fn is_fmp4_init_detects_valid_and_rejects_non_fmp4() {
        let init = make_init_segment(1, b"vide", 1000, 90000, 3000);
        assert!(is_fmp4_init(&init));

        let ftyp_only = make_ftyp();
        assert!(is_fmp4_init(&ftyp_only));

        let frag = make_fragment(1, 1, 0, &[3000, 3000], b"framedata");
        assert!(!is_fmp4_init(&frag));

        let ts_pkt = vec![0x47u8; 188];
        assert!(!is_fmp4_init(&ts_pkt));

        let adts_aac = [0xFFu8, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC, 0x00, 0x01, 0x02];
        assert!(!is_fmp4_init(&adts_aac));

        assert!(!is_fmp4_init(&[]));
        assert!(!is_fmp4_init(b"short"));
    }

    #[test]
    fn mux_fmp4_files_merges_tracks_and_interleaves_fragments() {
        let dir = TempDir::new("mux_fmp4");
        let v_init_path = dir.path().join("v_init.mp4");
        let a_init_path = dir.path().join("a_init.mp4");
        let v_seg1 = dir.path().join("v_00001.seg");
        let v_seg2 = dir.path().join("v_00002.seg");
        let a_seg1 = dir.path().join("a_00001.seg");
        let a_seg2 = dir.path().join("a_00002.seg");
        let dst = dir.path().join("out.mp4");

        std::fs::write(&v_init_path, make_init_segment(5, b"vide", 1000, 90000, 3000)).unwrap();
        std::fs::write(&a_init_path, make_init_segment(9, b"soun", 1000, 48000, 1024)).unwrap();

        std::fs::write(&v_seg1, make_fragment(10, 5, 0, &[45000, 45000], b"VIDEO_SEG_1")).unwrap();
        std::fs::write(&v_seg2, make_fragment(11, 5, 90000, &[45000, 45000], b"VIDEO_SEG_2")).unwrap();
        std::fs::write(&a_seg1, make_fragment(20, 9, 0, &[24000, 24000], b"AUDIO_SEG_1")).unwrap();
        std::fs::write(&a_seg2, make_fragment(21, 9, 48000, &[24000, 24000], b"AUDIO_SEG_2")).unwrap();

        mux_fmp4_files(
            &v_init_path,
            &[v_seg1, v_seg2],
            &a_init_path,
            &[a_seg1, a_seg2],
            &dst,
            Some(99),
        )
        .unwrap();

        let bytes = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&bytes).unwrap();
        assert_eq!(&top[0].fourcc, b"ftyp");
        assert_eq!(&top[1].fourcc, b"moov");

        let moov_payload = top[1].payload(&bytes);
        let moov_children = scan_boxes(moov_payload).unwrap();
        let mvhd_span = moov_children.iter().find(|b| &b.fourcc == b"mvhd").unwrap();
        let mvhd_p = mvhd_span.payload(moov_payload);
        assert_eq!(read_u32_be(&mvhd_p[12..16]), Some(1000));
        assert_eq!(read_u32_be(&mvhd_p[16..20]), Some(2000));
        assert_eq!(read_u32_be(&mvhd_p[96..100]), Some(3));

        let trak_ids: Vec<u32> = moov_children
            .iter()
            .filter(|b| &b.fourcc == b"trak")
            .map(|b| inspect_trak(b.payload(moov_payload)).0.unwrap())
            .collect();
        assert_eq!(trak_ids, vec![1, 2]);

        let mvex_span = moov_children.iter().find(|b| &b.fourcc == b"mvex").unwrap();
        let mvex_p = mvex_span.payload(moov_payload);
        let mvex_children = scan_boxes(mvex_p).unwrap();
        let mehd_span = mvex_children.iter().find(|b| &b.fourcc == b"mehd").unwrap();
        assert_eq!(read_u32_be(&mehd_span.payload(mvex_p)[4..8]), Some(2000));
        let trex_ids: Vec<u32> = mvex_children
            .iter()
            .filter(|b| &b.fourcc == b"trex")
            .map(|b| read_u32_be(&b.payload(mvex_p)[4..8]).unwrap())
            .collect();
        assert_eq!(trex_ids, vec![1, 2]);

        let moofs: Vec<_> = top.iter().filter(|b| &b.fourcc == b"moof").collect();
        let mdats: Vec<_> = top.iter().filter(|b| &b.fourcc == b"mdat").collect();
        assert_eq!(moofs.len(), 4);
        assert_eq!(mdats.len(), 4);

        let mut seqs = Vec::new();
        let mut frag_tids = Vec::new();
        for m in moofs {
            let mp = m.payload(&bytes);
            for mc in scan_boxes(mp).unwrap() {
                if &mc.fourcc == b"mfhd" {
                    seqs.push(read_u32_be(&mc.payload(mp)[4..8]).unwrap());
                } else if &mc.fourcc == b"traf" {
                    let tp = mc.payload(mp);
                    for tc in scan_boxes(tp).unwrap() {
                        if &tc.fourcc == b"tfhd" {
                            frag_tids.push(read_u32_be(&tc.payload(tp)[4..8]).unwrap());
                        }
                    }
                }
            }
        }
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        assert_eq!(frag_tids, vec![1, 2, 1, 2]);
        assert_eq!(mdats[0].payload(&bytes), b"VIDEO_SEG_1");
        assert_eq!(mdats[1].payload(&bytes), b"AUDIO_SEG_1");
        assert_eq!(mdats[2].payload(&bytes), b"VIDEO_SEG_2");
        assert_eq!(mdats[3].payload(&bytes), b"AUDIO_SEG_2");
    }

    #[test]
    fn mux_two_fmp4_files_merges_streams_and_rejects_unfragmented() {
        let dir = TempDir::new("mux_two");
        let v_mp4 = dir.path().join("video.mp4");
        let a_mp4 = dir.path().join("audio.mp4");
        let dst = dir.path().join("merged.mp4");

        let mut v_bytes = make_init_segment(1, b"vide", 1000, 90000, 3000);
        v_bytes.extend_from_slice(&make_fragment(1, 1, 0, &[90000], b"V1"));
        v_bytes.extend_from_slice(&make_fragment(2, 1, 90000, &[90000], b"V2"));
        std::fs::write(&v_mp4, &v_bytes).unwrap();

        let mut a_bytes = make_init_segment(1, b"soun", 1000, 48000, 1024);
        a_bytes.extend_from_slice(&make_fragment(1, 1, 0, &[48000], b"A1"));
        a_bytes.extend_from_slice(&make_fragment(2, 1, 48000, &[48000], b"A2"));
        std::fs::write(&a_mp4, &a_bytes).unwrap();

        mux_two_fmp4_files(&v_mp4, &a_mp4, &dst, None).unwrap();

        let out = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&out).unwrap();
        assert_eq!(&top[0].fourcc, b"ftyp");
        assert_eq!(&top[1].fourcc, b"moov");
        let moofs: Vec<_> = top.iter().filter(|b| &b.fourcc == b"moof").collect();
        assert_eq!(moofs.len(), 4);

        let no_moof = dir.path().join("no_moof.mp4");
        std::fs::write(&no_moof, make_init_segment(1, b"vide", 1000, 90000, 3000)).unwrap();
        let err = mux_two_fmp4_files(&no_moof, &a_mp4, &dst, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let no_moov = dir.path().join("no_moov.mp4");
        std::fs::write(&no_moov, make_ftyp()).unwrap();
        let err2 = mux_two_fmp4_files(&no_moov, &a_mp4, &dst, None).unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn finalize_fmp4_audio_emits_accurate_sidx_and_durations() {
        let dir = TempDir::new("finalize_audio");
        let a_init = dir.path().join("a_init.mp4");
        let seg1 = dir.path().join("a_00001.seg");
        let seg2 = dir.path().join("a_00002.seg");
        let seg3 = dir.path().join("a_00003.seg");
        let dst = dir.path().join("audio.m4a");

        std::fs::write(&a_init, make_init_segment(1, b"soun", 1000, 48000, 1024)).unwrap();
        std::fs::write(&seg1, make_fragment(7, 1, 0, &[24000, 24000], b"AAAA1111")).unwrap();
        std::fs::write(&seg2, make_fragment(8, 1, 48000, &[48000], b"BBBB22223333")).unwrap();
        std::fs::write(&seg3, make_fragment(9, 1, 96000, &[24000], b"CCCC4444")).unwrap();

        finalize_fmp4_audio(&a_init, &[seg1, seg2, seg3], &dst, None).unwrap();

        let out = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&out).unwrap();
        assert_eq!(&top[0].fourcc, b"ftyp");
        assert_eq!(&top[1].fourcc, b"moov");
        assert_eq!(&top[2].fourcc, b"sidx");
        assert_eq!(&top[3].fourcc, b"moof");

        let moov_p = top[1].payload(&out);
        let moov_children = scan_boxes(moov_p).unwrap();
        let mvhd_p = moov_children
            .iter()
            .find(|b| &b.fourcc == b"mvhd")
            .unwrap()
            .payload(moov_p);
        assert_eq!(read_u32_be(&mvhd_p[16..20]), Some(2500));

        let sidx_p = top[2].payload(&out);
        assert_eq!(sidx_p[0], 0);
        assert_eq!(read_u32_be(&sidx_p[4..8]), Some(1));
        assert_eq!(read_u32_be(&sidx_p[8..12]), Some(48000));
        assert_eq!(read_u32_be(&sidx_p[12..16]), Some(0));
        assert_eq!(read_u32_be(&sidx_p[16..20]), Some(0));
        let ref_count = u16::from_be_bytes([sidx_p[22], sidx_p[23]]) as usize;
        assert_eq!(ref_count, 3);

        let mut sidx_total_bytes = 0usize;
        let mut sidx_total_dur = 0u32;
        for i in 0..ref_count {
            let off = 24 + i * 12;
            let ref_size = read_u32_be(&sidx_p[off..off + 4]).unwrap() & 0x7FFF_FFFF;
            let sub_dur = read_u32_be(&sidx_p[off + 4..off + 8]).unwrap();
            let sap = read_u32_be(&sidx_p[off + 8..off + 12]).unwrap();
            assert_eq!(sap, 0x9000_0000);
            sidx_total_bytes += ref_size as usize;
            sidx_total_dur += sub_dur;
        }
        let mfra_box = top.last().unwrap();
        assert_eq!(&mfra_box.fourcc, b"mfra");
        let mfra_children = scan_boxes(mfra_box.payload(&out)).unwrap();
        assert!(mfra_children.iter().any(|b| &b.fourcc == b"tfra"));
        assert_eq!(&mfra_children.last().unwrap().fourcc, b"mfro");
        let segment_bytes = mfra_box.start - top[2].end;
        assert_eq!(sidx_total_bytes, segment_bytes);
        assert_eq!(sidx_total_dur, 120_000);
    }

    #[test]
    fn tfhd_base_data_offset_preserves_nonzero_relative_offset() {
        let dir = TempDir::new("tfhd_rel");
        let init_p = dir.path().join("init.mp4");
        let seg_p = dir.path().join("seg.m4s");
        let dst_p = dir.path().join("out.mp4");
        std::fs::write(&init_p, make_init_segment(1, b"vide", 1000, 90000, 3000)).unwrap();

        let mut mfhd_p = vec![0u8; 8];
        mfhd_p[4..8].copy_from_slice(&1u32.to_be_bytes());
        let mfhd = build_box(b"mfhd", &mfhd_p);

        let orig_moof_offset = 24u64;
        let orig_base_data_offset = orig_moof_offset + 16;

        let mut tfhd_p = vec![0u8; 16];
        // Both base_data_offset_present (0x000001) and default_base_is_moof (0x020000) set
        tfhd_p[1..4].copy_from_slice(&[0x02, 0x00, 0x01]);
        tfhd_p[4..8].copy_from_slice(&1u32.to_be_bytes());
        tfhd_p[8..16].copy_from_slice(&orig_base_data_offset.to_be_bytes());
        let tfhd = build_box(b"tfhd", &tfhd_p);

        let mut trun_p = vec![0u8; 20];
        trun_p[1..4].copy_from_slice(&[0x00, 0x03, 0x01]);
        trun_p[4..8].copy_from_slice(&1u32.to_be_bytes());
        trun_p[8..12].copy_from_slice(&64i32.to_be_bytes());
        trun_p[12..16].copy_from_slice(&3000u32.to_be_bytes());
        trun_p[16..20].copy_from_slice(&4u32.to_be_bytes());
        let trun = build_box(b"trun", &trun_p);

        let mut traf_p = Vec::new();
        traf_p.extend_from_slice(&tfhd);
        traf_p.extend_from_slice(&trun);
        let traf = build_box(b"traf", &traf_p);

        let mut moof_p = Vec::new();
        moof_p.extend_from_slice(&mfhd);
        moof_p.extend_from_slice(&traf);
        let moof = build_box(b"moof", &moof_p);
        let mdat = build_box(b"mdat", b"ABCD");

        let mut seg_bytes = build_box(b"styp", &[0u8; 16]); // 24 bytes prefix so orig_moof_offset == 24
        seg_bytes.extend_from_slice(&moof);
        seg_bytes.extend_from_slice(&mdat);
        std::fs::write(&seg_p, &seg_bytes).unwrap();

        finalize_fmp4_single_or_muxed(&init_p, &[seg_p], &dst_p).unwrap();

        let out = std::fs::read(&dst_p).unwrap();
        let top = scan_boxes(&out).unwrap();
        let out_moof = top.iter().find(|b| &b.fourcc == b"moof").unwrap();
        let out_moof_p = out_moof.payload(&out);
        let traf_span = scan_boxes(out_moof_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"traf")
            .unwrap();
        let traf_p = traf_span.payload(out_moof_p);
        let tfhd_span = scan_boxes(traf_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"tfhd")
            .unwrap();
        let tfhd_out = tfhd_span.payload(traf_p);
        assert_eq!(
            read_u64_be(&tfhd_out[8..16]),
            Some(out_moof.start as u64 + 16)
        );
    }

    #[test]
    fn trun_data_offset_adjusted_when_free_box_between_moof_and_mdat() {
        let dir = TempDir::new("trun_gap");
        let init_p = dir.path().join("init.mp4");
        let seg_p = dir.path().join("seg.m4s");
        let dst_p = dir.path().join("out.mp4");
        std::fs::write(&init_p, make_init_segment(1, b"vide", 1000, 90000, 3000)).unwrap();

        let frag = make_fragment(1, 1, 0, &[3000], b"DATA1234");
        let frag_boxes = scan_boxes(&frag).unwrap();
        let moof_bytes = &frag[frag_boxes[0].start..frag_boxes[0].end];
        let mdat_bytes = &frag[frag_boxes[1].start..frag_boxes[1].end];
        let free_box = build_box(b"free", &[0u8; 32]); // 40-byte gap between moof and mdat

        let mut patched_moof = moof_bytes.to_vec();
        let moof_span = parse_box_span(&patched_moof, 0).unwrap();
        let moof_base = moof_span.start + moof_span.header_len;
        let moof_end = moof_span.end;
        for c in scan_boxes(&patched_moof[moof_base..moof_end]).unwrap() {
            if &c.fourcc == b"traf" {
                let tbase = moof_base + c.start + c.header_len;
                let tend = moof_base + c.end;
                for tc in scan_boxes(&patched_moof[tbase..tend]).unwrap() {
                    if &tc.fourcc == b"trun" {
                        let off = tbase + tc.start + tc.header_len + 8;
                        let orig = i32::from_be_bytes(patched_moof[off..off + 4].try_into().unwrap());
                        let shifted = orig + free_box.len() as i32;
                        patched_moof[off..off + 4].copy_from_slice(&shifted.to_be_bytes());
                    }
                }
            }
        }

        let mut seg_bytes = Vec::new();
        seg_bytes.extend_from_slice(&patched_moof);
        seg_bytes.extend_from_slice(&free_box);
        seg_bytes.extend_from_slice(mdat_bytes);
        std::fs::write(&seg_p, &seg_bytes).unwrap();

        finalize_fmp4_single_or_muxed(&init_p, &[seg_p], &dst_p).unwrap();

        let out = std::fs::read(&dst_p).unwrap();
        let top = scan_boxes(&out).unwrap();
        let out_moof = top.iter().find(|b| &b.fourcc == b"moof").unwrap();
        let out_mdat = top.iter().find(|b| &b.fourcc == b"mdat").unwrap();
        let moof_p = out_moof.payload(&out);
        let traf_span = scan_boxes(moof_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"traf")
            .unwrap();
        let traf_p = traf_span.payload(moof_p);
        let trun_span = scan_boxes(traf_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"trun")
            .unwrap();
        let trun_p = trun_span.payload(traf_p);
        let data_offset = i32::from_be_bytes(trun_p[8..12].try_into().unwrap());
        assert_eq!(
            out_moof.start as i64 + i64::from(data_offset),
            (out_mdat.start + out_mdat.header_len) as i64
        );
    }

    #[test]
    fn mux_rescales_audio_edts_elst_when_mvhd_timescales_differ() {
        let dir = TempDir::new("elst_rescale");
        let v_init = dir.path().join("v_init.mp4");
        let a_init = dir.path().join("a_init.mp4");
        let v_seg = dir.path().join("v_1.seg");
        let a_seg = dir.path().join("a_1.seg");
        let dst = dir.path().join("out.mp4");

        // Video mvhd timescale = 90000
        std::fs::write(&v_init, make_init_segment(1, b"vide", 90000, 90000, 3000)).unwrap();

        // Audio mvhd timescale = 1000, with edts -> elst (both v0 entry with dur=500 -> 45000, and v1 test)
        let mut elst_p = Vec::new();
        elst_p.push(0); // version 0
        elst_p.extend_from_slice(&[0u8; 3]);
        elst_p.extend_from_slice(&2u32.to_be_bytes());
        // Entry 1: empty edit (media_time = -1, duration = 500 at ts=1000 => 45000 at ts=90000)
        elst_p.extend_from_slice(&500u32.to_be_bytes());
        elst_p.extend_from_slice(&(-1i32).to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
        // Entry 2: media edit (media_time = 1024, duration = 1000 at ts=1000 => 90000 at ts=90000)
        elst_p.extend_from_slice(&1000u32.to_be_bytes());
        elst_p.extend_from_slice(&1024i32.to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
        let elst = build_box(b"elst", &elst_p);
        let edts = build_box(b"edts", &elst);

        let ftyp = make_ftyp();
        let mvhd = make_mvhd_v0(1000, 0, 2);
        let tkhd = make_tkhd_v0(1, 0);
        let mdhd = make_mdhd_v0(48000, 0);
        let hdlr = make_hdlr(b"soun");
        let minf = build_box(b"minf", &[]);
        let mut mdia_p = Vec::new();
        mdia_p.extend_from_slice(&mdhd);
        mdia_p.extend_from_slice(&hdlr);
        mdia_p.extend_from_slice(&minf);
        let mdia = build_box(b"mdia", &mdia_p);
        let mut trak_p = Vec::new();
        trak_p.extend_from_slice(&tkhd);
        trak_p.extend_from_slice(&edts);
        trak_p.extend_from_slice(&mdia);
        let trak = build_box(b"trak", &trak_p);
        let mvex = build_box(b"mvex", &make_trex(1, 1024));
        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&trak);
        moov_p.extend_from_slice(&mvex);
        let mut a_init_bytes = Vec::new();
        a_init_bytes.extend_from_slice(&ftyp);
        a_init_bytes.extend_from_slice(&build_box(b"moov", &moov_p));
        std::fs::write(&a_init, &a_init_bytes).unwrap();

        std::fs::write(&v_seg, make_fragment(1, 1, 0, &[90000], b"VID1")).unwrap();
        std::fs::write(&a_seg, make_fragment(1, 1, 0, &[48000], b"AUD1")).unwrap();

        mux_fmp4_files(&v_init, &[v_seg], &a_init, &[a_seg], &dst, None).unwrap();

        let out = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&out).unwrap();
        let moov_span = top.iter().find(|b| &b.fourcc == b"moov").unwrap();
        let moov_payload = moov_span.payload(&out);
        let traks: Vec<_> = scan_boxes(moov_payload)
            .unwrap()
            .into_iter()
            .filter(|b| &b.fourcc == b"trak")
            .collect();
        assert_eq!(traks.len(), 2);

        let a_trak_p = traks[1].payload(moov_payload);
        let edts_span = scan_boxes(a_trak_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"edts")
            .unwrap();
        let edts_p = edts_span.payload(a_trak_p);
        let elst_span = scan_boxes(edts_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"elst")
            .unwrap();
        let elst_out = elst_span.payload(edts_p);
        assert_eq!(elst_out[0], 0);
        assert_eq!(read_u32_be(&elst_out[8..12]), Some(45_000));
        assert_eq!(
            i32::from_be_bytes(elst_out[12..16].try_into().unwrap()),
            -1
        );
        assert_eq!(read_u32_be(&elst_out[20..24]), Some(90_000));
        assert_eq!(
            i32::from_be_bytes(elst_out[24..28].try_into().unwrap()),
            1024
        );

        // Also test v1 elst rescaling directly
        let mut elst_v1 = vec![1u8, 0, 0, 0];
        elst_v1.extend_from_slice(&1u32.to_be_bytes());
        elst_v1.extend_from_slice(&2000u64.to_be_bytes());
        elst_v1.extend_from_slice(&512i64.to_be_bytes());
        elst_v1.extend_from_slice(&1i16.to_be_bytes());
        elst_v1.extend_from_slice(&0i16.to_be_bytes());
        let rescaled_v1 = rescale_elst_payload(&elst_v1, 1000, 90000).unwrap();
        assert_eq!(rescaled_v1[0], 1);
        assert_eq!(read_u64_be(&rescaled_v1[8..16]), Some(180_000));
    }

    #[test]
    fn finalize_fmp4_single_or_muxed_preserves_both_vide_and_soun_tracks() {
        let dir = TempDir::new("muxed_single_hls");
        let init_p = dir.path().join("init.mp4");
        let seg1 = dir.path().join("seg_00001.seg");
        let dst = dir.path().join("out.mp4");

        let ftyp = make_ftyp();
        let mvhd = make_mvhd_v0(1000, 0, 3);
        let v_trak = {
            let mut mdia_p = Vec::new();
            mdia_p.extend_from_slice(&make_mdhd_v0(90000, 0));
            mdia_p.extend_from_slice(&make_hdlr(b"vide"));
            mdia_p.extend_from_slice(&build_box(b"minf", &[]));
            let mut trak_p = Vec::new();
            trak_p.extend_from_slice(&make_tkhd_v0(1, 0));
            trak_p.extend_from_slice(&build_box(b"mdia", &mdia_p));
            build_box(b"trak", &trak_p)
        };
        let a_trak = {
            let mut mdia_p = Vec::new();
            mdia_p.extend_from_slice(&make_mdhd_v0(48000, 0));
            mdia_p.extend_from_slice(&make_hdlr(b"soun"));
            mdia_p.extend_from_slice(&build_box(b"minf", &[]));
            let mut trak_p = Vec::new();
            trak_p.extend_from_slice(&make_tkhd_v0(2, 0));
            trak_p.extend_from_slice(&build_box(b"mdia", &mdia_p));
            build_box(b"trak", &trak_p)
        };
        let mut mvex_p = Vec::new();
        mvex_p.extend_from_slice(&make_mehd_v0(0));
        mvex_p.extend_from_slice(&make_trex(1, 3000));
        mvex_p.extend_from_slice(&make_trex(2, 1024));
        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&v_trak);
        moov_p.extend_from_slice(&a_trak);
        moov_p.extend_from_slice(&build_box(b"mvex", &mvex_p));

        let mut init_bytes = Vec::new();
        init_bytes.extend_from_slice(&ftyp);
        init_bytes.extend_from_slice(&build_box(b"moov", &moov_p));
        std::fs::write(&init_p, &init_bytes).unwrap();

        let mut seg_bytes = Vec::new();
        seg_bytes.extend_from_slice(&make_fragment(1, 1, 0, &[90000], b"VIDEO"));
        seg_bytes.extend_from_slice(&make_fragment(2, 2, 0, &[48000], b"AUDIO"));
        std::fs::write(&seg1, &seg_bytes).unwrap();

        finalize_fmp4_single_or_muxed(&init_p, &[seg1], &dst).unwrap();

        let out = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&out).unwrap();
        let moov_span = top.iter().find(|b| &b.fourcc == b"moov").unwrap();
        let moov_parsed = parse_moov(moov_span.payload(&out)).unwrap();
        assert_eq!(moov_parsed.tracks.len(), 2);
        assert_eq!(moov_parsed.tracks[0].1.as_ref(), Some(b"vide"));
        assert_eq!(moov_parsed.tracks[1].1.as_ref(), Some(b"soun"));
        assert_eq!(moov_parsed.mvhd_duration, 1000);
        assert_eq!(moov_parsed.mehd_duration, Some(1000));
    }

    #[test]
    fn mfra_and_mfro_boxes_enable_o1_seek_table_lookup() {
        let dir = TempDir::new("mfra_check");
        let v_mp4 = dir.path().join("v.mp4");
        let a_mp4 = dir.path().join("a.mp4");
        let dst = dir.path().join("out.mp4");

        let mut v_bytes = make_init_segment(1, b"vide", 1000, 90000, 3000);
        v_bytes.extend_from_slice(&make_fragment(1, 1, 0, &[90000], b"V1"));
        v_bytes.extend_from_slice(&make_fragment(2, 1, 90000, &[90000], b"V2"));
        std::fs::write(&v_mp4, &v_bytes).unwrap();

        let mut a_bytes = make_init_segment(1, b"soun", 1000, 48000, 1024);
        a_bytes.extend_from_slice(&make_fragment(1, 1, 0, &[48000], b"A1"));
        a_bytes.extend_from_slice(&make_fragment(2, 1, 48000, &[48000], b"A2"));
        std::fs::write(&a_mp4, &a_bytes).unwrap();

        mux_two_fmp4_files(&v_mp4, &a_mp4, &dst, None).unwrap();

        let out = std::fs::read(&dst).unwrap();
        let mfra_len = read_u32_be(&out[out.len() - 4..]).unwrap() as usize;
        assert_eq!(&out[out.len() - 12..out.len() - 8], b"mfro");
        let mfra_start = out.len() - mfra_len;
        let mfra_span = parse_box_span(&out, mfra_start).unwrap();
        assert_eq!(&mfra_span.fourcc, b"mfra");
        assert_eq!(mfra_span.end, out.len());

        let mfra_children = scan_boxes(mfra_span.payload(&out)).unwrap();
        let tfras: Vec<_> = mfra_children
            .iter()
            .filter(|b| &b.fourcc == b"tfra")
            .collect();
        assert_eq!(tfras.len(), 2);
        assert_eq!(&mfra_children.last().unwrap().fourcc, b"mfro");

        let top = scan_boxes(&out).unwrap();
        let moof_offsets: Vec<u64> = top
            .iter()
            .filter(|b| &b.fourcc == b"moof")
            .map(|b| b.start as u64)
            .collect();
        assert_eq!(moof_offsets.len(), 4);

        let tfra1 = tfras[0].payload(mfra_span.payload(&out));
        assert_eq!(read_u32_be(&tfra1[4..8]), Some(1));
        assert_eq!(read_u32_be(&tfra1[12..16]), Some(2));
        assert_eq!(read_u32_be(&tfra1[20..24]), Some(moof_offsets[0] as u32));
        assert_eq!(read_u32_be(&tfra1[31..35]), Some(moof_offsets[2] as u32));

        let tfra2 = tfras[1].payload(mfra_span.payload(&out));
        assert_eq!(read_u32_be(&tfra2[4..8]), Some(2));
        assert_eq!(read_u32_be(&tfra2[12..16]), Some(2));
        assert_eq!(read_u32_be(&tfra2[20..24]), Some(moof_offsets[1] as u32));
        assert_eq!(read_u32_be(&tfra2[31..35]), Some(moof_offsets[3] as u32));
    }

    fn make_synthetic_adts_frame_ch(payload: &[u8], chan_cfg: u8, rdb_minus_1: u8) -> Vec<u8> {
        let frame_len = 7 + payload.len();
        let profile = 1u8;
        let freq_idx = 4u8;
        let b0 = 0xffu8;
        let b1 = 0xf1u8;
        let b2 = (profile << 6) | (freq_idx << 2) | (chan_cfg >> 2);
        let b3 = ((chan_cfg & 0x03) << 6) | (((frame_len >> 11) & 0x03) as u8);
        let b4 = ((frame_len >> 3) & 0xff) as u8;
        let b5 = (((frame_len & 0x07) as u8) << 5) | 0x1f;
        let b6 = 0xfcu8 | (rdb_minus_1 & 0x03);
        let mut out = vec![b0, b1, b2, b3, b4, b5, b6];
        out.extend_from_slice(payload);
        out
    }

    fn make_synthetic_adts_frame(payload: &[u8]) -> Vec<u8> {
        make_synthetic_adts_frame_ch(payload, 2, 0)
    }

    fn make_id3v2_priv_timestamp_tag(pts_90k: u64) -> Vec<u8> {
        let mut frame_body = Vec::new();
        frame_body.extend_from_slice(HLS_TIMESTAMP_PRIV_OWNER);
        frame_body.extend_from_slice(&pts_90k.to_be_bytes());
        let fsz = frame_body.len() as u32;
        let mut tag_body = Vec::new();
        tag_body.extend_from_slice(b"PRIV");
        tag_body.extend_from_slice(&[
            ((fsz >> 21) & 0x7f) as u8,
            ((fsz >> 14) & 0x7f) as u8,
            ((fsz >> 7) & 0x7f) as u8,
            (fsz & 0x7f) as u8,
        ]);
        tag_body.extend_from_slice(&[0, 0]);
        tag_body.extend_from_slice(&frame_body);
        let tsz = tag_body.len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"ID3\x04\x00\x00");
        out.extend_from_slice(&[
            ((tsz >> 21) & 0x7f) as u8,
            ((tsz >> 14) & 0x7f) as u8,
            ((tsz >> 7) & 0x7f) as u8,
            (tsz & 0x7f) as u8,
        ]);
        out.extend_from_slice(&tag_body);
        out
    }

    #[test]
    fn mux_fmp4_video_with_adts_audio_produces_valid_av_mp4() {
        let dir = TempDir::new("adts_mux");
        let v_init = dir.path().join("v_init.mp4");
        let v_seg = dir.path().join("v_00001.seg");
        let a_seg = dir.path().join("a_00001.seg");
        let dst = dir.path().join("out.mp4");

        std::fs::write(&v_init, make_init_segment(1, b"vide", 1000, 90000, 3000)).unwrap();
        std::fs::write(&v_seg, make_fragment(1, 1, 0, &[45000, 45000], b"VIDDAT")).unwrap();

        let mut a_bytes = Vec::new();
        a_bytes.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x04TEST");
        a_bytes.extend_from_slice(&make_synthetic_adts_frame(b"AAC1"));
        a_bytes.extend_from_slice(&make_synthetic_adts_frame(b"AAC23"));
        std::fs::write(&a_seg, a_bytes).unwrap();

        assert!(is_adts_audio_file(&a_seg));
        mux_fmp4_video_with_adts_audio(&v_init, &[v_seg], &[a_seg], &dst, Some(1)).unwrap();

        let out = std::fs::read(&dst).unwrap();
        assert_eq!(&out[4..8], b"ftyp");
        let top = scan_boxes(&out).unwrap();
        let moov_span = top.iter().find(|b| &b.fourcc == b"moov").unwrap();
        let moov = parse_moov(moov_span.payload(&out)).unwrap();
        assert_eq!(moov.tracks.len(), 2);
        assert_eq!(moov.tracks[0].1.as_ref(), Some(b"vide"));
        assert_eq!(moov.tracks[1].1.as_ref(), Some(b"soun"));
        assert!(moov.tracks[1].0.trak_box.windows(4).any(|w| w == b"mp4a"));
        assert!(moov.tracks[1].0.trak_box.windows(4).any(|w| w == b"esds"));

        let moofs: Vec<_> = top.iter().filter(|b| &b.fourcc == b"moof").collect();
        let mdats: Vec<_> = top.iter().filter(|b| &b.fourcc == b"mdat").collect();
        assert_eq!(moofs.len(), 2);
        assert_eq!(mdats.len(), 2);
        assert!(out.windows(4).any(|w| w == b"AAC1"));
        assert_eq!(&out[out.len() - 12..out.len() - 8], b"mfro");
    }

    #[test]
    fn adts_mux_preserves_mono_channel_count_and_multiblock_duration() {
        let dir = TempDir::new("adts_mono");
        let v_init = dir.path().join("v_init.mp4");
        let v_seg = dir.path().join("v_00001.seg");
        let a_seg = dir.path().join("a_00001.seg");
        let dst = dir.path().join("out_mono.mp4");

        std::fs::write(&v_init, make_init_segment(1, b"vide", 1000, 90000, 3000)).unwrap();
        std::fs::write(&v_seg, make_fragment(1, 1, 0, &[45000], b"VID1")).unwrap();

        let mut a_bytes = Vec::new();
        a_bytes.extend_from_slice(&make_synthetic_adts_frame_ch(b"MONO_2BLK", 1, 1));
        std::fs::write(&a_seg, a_bytes).unwrap();

        let parsed = parse_adts_segment(&a_seg).unwrap();
        assert_eq!(parsed.chan_cfg, 1);
        assert_eq!(parsed.total_samples, 2048);
        assert_eq!(parsed.sample_durations, vec![2048]);

        mux_fmp4_video_with_adts_audio(&v_init, &[v_seg], &[a_seg], &dst, None).unwrap();
        let out = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&out).unwrap();
        let moov_span = top.iter().find(|b| &b.fourcc == b"moov").unwrap();
        let moov = parse_moov(moov_span.payload(&out)).unwrap();
        let a_trak = &moov.tracks[1].0.trak_box;

        // Inspect mp4a channel count inside stsd -> mp4a (bytes 16..18 of mp4a payload)
        let mp4a_pos = a_trak.windows(4).position(|w| w == b"mp4a").unwrap() - 4;
        let mp4a_span = parse_box_span(a_trak, mp4a_pos).unwrap();
        let mp4a_p = mp4a_span.payload(a_trak);
        assert_eq!(u16::from_be_bytes([mp4a_p[16], mp4a_p[17]]), 1);
    }

    #[test]
    fn adts_id3v2_priv_pts_aligns_tfdt_and_elst_with_video_tfdt() {
        let dir = TempDir::new("adts_pts_sync");
        let v_init = dir.path().join("v_init.mp4");
        let v_seg = dir.path().join("v_00001.seg");
        let a_seg = dir.path().join("a_00001.seg");
        let dst = dir.path().join("out_sync.mp4");

        // Build video init with edts/elst starting at media_time = 9_000_000 (100.0s at 90kHz)
        let mut elst_p = vec![0u8, 0, 0, 0];
        elst_p.extend_from_slice(&1u32.to_be_bytes());
        elst_p.extend_from_slice(&1000u32.to_be_bytes());
        elst_p.extend_from_slice(&9_000_000i32.to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
        let edts = build_box(b"edts", &build_box(b"elst", &elst_p));

        let mut mdia_p = Vec::new();
        mdia_p.extend_from_slice(&make_mdhd_v0(90000, 0));
        mdia_p.extend_from_slice(&make_hdlr(b"vide"));
        mdia_p.extend_from_slice(&build_box(b"minf", &[]));
        let mut trak_p = Vec::new();
        trak_p.extend_from_slice(&make_tkhd_v0(1, 0));
        trak_p.extend_from_slice(&edts);
        trak_p.extend_from_slice(&build_box(b"mdia", &mdia_p));
        let mvex = build_box(b"mvex", &make_trex(1, 3000));
        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&make_mvhd_v0(1000, 0, 2));
        moov_p.extend_from_slice(&build_box(b"trak", &trak_p));
        moov_p.extend_from_slice(&mvex);
        let mut v_init_bytes = make_ftyp();
        v_init_bytes.extend_from_slice(&build_box(b"moov", &moov_p));
        std::fs::write(&v_init, v_init_bytes).unwrap();

        // Video tfdt = 9_000_000 (100.0s @ 90kHz)
        std::fs::write(&v_seg, make_fragment(1, 1, 9_000_000, &[90_000], b"VID")).unwrap();

        // Audio ADTS ID3v2 PRIV PTS = 9_045_000 (100.5s @ 90kHz), sample_rate = 44100 Hz
        // Expected audio tfdt = 9_045_000 * 44100 / 90_000 = 4_432_050
        let mut a_bytes = make_id3v2_priv_timestamp_tag(9_045_000);
        a_bytes.extend_from_slice(&make_synthetic_adts_frame(b"AAC_SYNC"));
        std::fs::write(&a_seg, a_bytes).unwrap();

        let parsed = parse_adts_segment(&a_seg).unwrap();
        assert_eq!(parsed.pts_90k, Some(9_045_000));

        mux_fmp4_video_with_adts_audio(&v_init, &[v_seg], &[a_seg], &dst, None).unwrap();
        let out = std::fs::read(&dst).unwrap();
        let top = scan_boxes(&out).unwrap();
        let moov_span = top.iter().find(|b| &b.fourcc == b"moov").unwrap();
        let moov = parse_moov(moov_span.payload(&out)).unwrap();
        assert_eq!(
            extract_trak_elst_media_time(&moov.tracks[1].0.trak_box),
            Some(4_432_050)
        );

        let moofs: Vec<_> = top.iter().filter(|b| &b.fourcc == b"moof").collect();
        assert_eq!(moofs.len(), 2);
        let a_moof_p = moofs[1].payload(&out);
        let a_traf = scan_boxes(a_moof_p)
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"traf")
            .unwrap();
        let a_tfdt = scan_boxes(a_traf.payload(a_moof_p))
            .unwrap()
            .into_iter()
            .find(|b| &b.fourcc == b"tfdt")
            .unwrap();
        let tfdt_val = read_u64_be(&a_tfdt.payload(a_traf.payload(a_moof_p))[4..12]).unwrap();
        assert_eq!(tfdt_val, 4_432_050);
    }

    #[test]
    fn cancellable_mux_aborts_immediately_and_cleans_partial_output() {
        let dir = TempDir::new("mux_cancel");
        let a_init = dir.path().join("a_init.mp4");
        let seg1 = dir.path().join("a_00001.seg");
        let dst = dir.path().join("out.m4a");
        std::fs::write(&a_init, make_init_segment(1, b"soun", 1000, 48000, 1024)).unwrap();
        std::fs::write(&seg1, make_fragment(1, 1, 0, &[48000], b"AUDIO")).unwrap();

        let cancel = AtomicBool::new(true);
        let err = finalize_fmp4_audio_cancellable(&a_init, &[seg1], &dst, None, Some(&cancel))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!dst.exists());
    }
}
