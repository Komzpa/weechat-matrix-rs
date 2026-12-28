//! Read the duration and display size an MP4 or QuickTime file records, so
//! an uploaded video carries them in its `info`. Unknown facts stay `None`.

use std::convert::TryInto;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaFacts {
    pub duration_ms: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Duration and display size from an MP4 or QuickTime movie header.
pub fn facts(bytes: &[u8]) -> MediaFacts {
    let mut facts = MediaFacts::default();
    if bytes.get(4..8) != Some(b"ftyp") {
        return facts;
    }
    let Some(moov) = child(bytes, b"moov") else {
        return facts;
    };
    if let Some(mvhd) = child(moov, b"mvhd") {
        facts.duration_ms = movie_duration(mvhd);
    }
    for (_, trak) in children(moov).filter(|(kind, _)| *kind == b"trak") {
        if handler(trak) != Some(b"vide") {
            continue;
        }
        if let Some((width, height)) = child(trak, b"tkhd").and_then(track_size)
        {
            facts.width = Some(width);
            facts.height = Some(height);
            break;
        }
    }
    facts
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// Iterate the boxes directly inside `bytes`, yielding type and payload.
fn children(bytes: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let size = be32(bytes, at)? as u64;
        let kind: &[u8; 4] = bytes.get(at + 4..at + 8)?.try_into().ok()?;
        let (header, size) = match size {
            0 => (8, (bytes.len() - at) as u64),
            1 => (16, be64(bytes, at + 8)?),
            size => (8, size),
        };
        if size < header as u64 || size > (bytes.len() - at) as u64 {
            return None;
        }
        let payload = &bytes[at + header..at + size as usize];
        at += size as usize;
        Some((kind, payload))
    })
}

fn child<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(bytes)
        .find(|(found, _)| *found == kind)
        .map(|(_, payload)| payload)
}

fn handler(trak: &[u8]) -> Option<&[u8]> {
    let hdlr = child(child(trak, b"mdia")?, b"hdlr")?;
    hdlr.get(8..12)
}

fn movie_duration(mvhd: &[u8]) -> Option<u64> {
    let (scale, duration) = match *mvhd.first()? {
        0 => (be32(mvhd, 12)?, u64::from(be32(mvhd, 16)?)),
        1 => (be32(mvhd, 20)?, be64(mvhd, 24)?),
        _ => return None,
    };
    // All ones marks an unknown duration; fragmented files record zero.
    if scale == 0
        || duration == 0
        || duration == u64::MAX
        || duration == u64::from(u32::MAX)
    {
        return None;
    }
    Some(
        (u128::from(duration) * 1000 / u128::from(scale))
            .try_into()
            .ok()?,
    )
}

fn track_size(tkhd: &[u8]) -> Option<(u32, u32)> {
    let matrix = match *tkhd.first()? {
        0 => 40,
        1 => 52,
        _ => return None,
    };
    let width = be32(tkhd, matrix + 36)? >> 16;
    let height = be32(tkhd, matrix + 40)? >> 16;
    if width == 0 || height == 0 {
        return None;
    }
    // A quarter-turn matrix (a = d = 0) presents the frame rotated.
    let (a, d) = (be32(tkhd, matrix)?, be32(tkhd, matrix + 16)?);
    Some(if a == 0 && d == 0 {
        (height, width)
    } else {
        (width, height)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    pub(crate) fn trak(
        handler: &[u8; 4],
        size: Option<(u32, u32, bool)>,
    ) -> Vec<u8> {
        let mut tkhd = vec![0u8; 84];
        if let Some((w, h, rotated)) = size {
            let (a, b) = if rotated {
                (0u32, 0x0001_0000u32)
            } else {
                (0x0001_0000, 0)
            };
            tkhd[40..44].copy_from_slice(&a.to_be_bytes());
            tkhd[44..48].copy_from_slice(&b.to_be_bytes());
            tkhd[56..60].copy_from_slice(
                &(if rotated { 0u32 } else { 0x0001_0000 }).to_be_bytes(),
            );
            tkhd[76..80].copy_from_slice(&(w << 16).to_be_bytes());
            tkhd[80..84].copy_from_slice(&(h << 16).to_be_bytes());
        }
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(handler);
        let mdia = boxed(b"mdia", &boxed(b"hdlr", &hdlr));
        boxed(b"trak", &[boxed(b"tkhd", &tkhd), mdia].concat())
    }

    /// A minimal ISO media file: `ftyp`, an `mdat` before `moov` as phone
    /// cameras write it, a movie header and the given tracks.
    pub(crate) fn mp4(
        brand: &[u8; 4],
        seconds: u32,
        tracks: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&600u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&(seconds * 600 + 300).to_be_bytes());
        let moov =
            boxed(b"moov", &[boxed(b"mvhd", &mvhd), tracks.concat()].concat());
        let mut ftyp = brand.to_vec();
        ftyp.extend_from_slice(&[0, 0, 2, 0]);
        ftyp.extend_from_slice(b"isomiso2mp41");
        [boxed(b"ftyp", &ftyp), boxed(b"mdat", &[0x55; 64]), moov].concat()
    }

    pub(crate) fn video_mp4() -> Vec<u8> {
        mp4(
            b"isom",
            12,
            &[trak(b"vide", Some((720, 1280, false))), trak(b"soun", None)],
        )
    }

    #[test]
    fn mp4_facts_come_from_the_movie_and_video_track_headers() {
        assert_eq!(
            facts(&video_mp4()),
            MediaFacts {
                duration_ms: Some(12_500),
                width: Some(720),
                height: Some(1280)
            }
        );
        let rotated =
            mp4(b"isom", 2, &[trak(b"vide", Some((1920, 1080, true)))]);
        assert_eq!(
            (facts(&rotated).width, facts(&rotated).height),
            (Some(1080), Some(1920))
        );
    }

    #[test]
    fn unknown_facts_are_omitted() {
        let audio = mp4(b"M4A ", 3, &[trak(b"soun", None)]);
        assert_eq!(
            facts(&audio),
            MediaFacts {
                duration_ms: Some(3_500),
                width: None,
                height: None
            }
        );
        let mut truncated = video_mp4();
        truncated.truncate(truncated.len() - 10);
        assert_eq!(facts(&truncated), MediaFacts::default());
        assert_eq!(facts(b"RIFF\0\0\0\0AVI "), MediaFacts::default());
    }
}
