//! Just enough ISO 9660 to label a data disc and recognize DVD-Video: read
//! the Primary Volume Descriptor, then scan the root directory for VIDEO_TS.
//! (DVD-Videos are UDF, but virtually all carry the ISO 9660 bridge format.)

use std::io::{Read, Seek, SeekFrom};

const SECTOR: u64 = 2048;

pub struct Pvd {
    pub volume_id: String,
    root_extent: u32,
    root_size: u32,
}

pub fn read_pvd<R: Read + Seek>(r: &mut R) -> Option<Pvd> {
    let mut buf = [0u8; SECTOR as usize];
    // Volume descriptors start at sector 16; the PVD is usually the first.
    for sector in 16..24u64 {
        r.seek(SeekFrom::Start(sector * SECTOR)).ok()?;
        r.read_exact(&mut buf).ok()?;
        if &buf[1..6] != b"CD001" {
            return None;
        }
        match buf[0] {
            1 => {
                // Root directory record lives at offset 156; multi-byte fields
                // are stored both-endian, the little-endian arm comes first.
                let root = &buf[156..190];
                return Some(Pvd {
                    volume_id: String::from_utf8_lossy(&buf[40..72]).trim().to_string(),
                    root_extent: u32::from_le_bytes(root[2..6].try_into().unwrap()),
                    root_size: u32::from_le_bytes(root[10..14].try_into().unwrap()),
                });
            }
            255 => return None, // terminator before any PVD
            _ => continue,
        }
    }
    None
}

/// True if the root directory contains a VIDEO_TS subdirectory.
pub fn has_video_ts<R: Read + Seek>(r: &mut R, pvd: &Pvd) -> bool {
    let sectors = (pvd.root_size as u64).div_ceil(SECTOR).clamp(1, 16);
    let mut buf = vec![0u8; (sectors * SECTOR) as usize];
    if r.seek(SeekFrom::Start(pvd.root_extent as u64 * SECTOR))
        .is_err()
        || r.read_exact(&mut buf).is_err()
    {
        return false;
    }
    let mut off = 0usize;
    while off + 33 < buf.len() {
        let len = buf[off] as usize;
        if len == 0 {
            // Records never span sectors; a zero length pads to the next one.
            off = (off / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        let name_len = buf[off + 32] as usize;
        let is_dir = buf[off + 25] & 0x02 != 0;
        if is_dir && off + 33 + name_len <= buf.len() {
            let name = &buf[off + 33..off + 33 + name_len];
            let name = name.split(|&b| b == b';').next().unwrap_or(name);
            if name.eq_ignore_ascii_case(b"VIDEO_TS") {
                return true;
            }
        }
        off += len;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Minimal synthetic image: PVD at sector 16, root dir at sector 20.
    fn image(with_video_ts: bool) -> Cursor<Vec<u8>> {
        let mut img = vec![0u8; 21 * SECTOR as usize];
        let pvd = 16 * SECTOR as usize;
        img[pvd] = 1;
        img[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        img[pvd + 40..pvd + 40 + 9].copy_from_slice(b"MY_MOVIE ");
        for b in &mut img[pvd + 49..pvd + 72] {
            *b = b' ';
        }
        let root = pvd + 156;
        img[root] = 34;
        img[root + 2..root + 6].copy_from_slice(&20u32.to_le_bytes());
        img[root + 10..root + 14].copy_from_slice(&(SECTOR as u32).to_le_bytes());
        if with_video_ts {
            let d = 20 * SECTOR as usize;
            let name = b"VIDEO_TS";
            img[d] = (33 + name.len()) as u8;
            img[d + 25] = 0x02;
            img[d + 32] = name.len() as u8;
            img[d + 33..d + 33 + name.len()].copy_from_slice(name);
        }
        Cursor::new(img)
    }

    #[test]
    fn pvd_and_video_ts() {
        let mut img = image(true);
        let pvd = read_pvd(&mut img).unwrap();
        assert_eq!(pvd.volume_id, "MY_MOVIE");
        assert!(has_video_ts(&mut img, &pvd));

        let mut img = image(false);
        let pvd = read_pvd(&mut img).unwrap();
        assert!(!has_video_ts(&mut img, &pvd));
    }

    #[test]
    fn garbage_is_not_a_pvd() {
        let mut img = Cursor::new(vec![0u8; 24 * SECTOR as usize]);
        assert!(read_pvd(&mut img).is_none());
    }
}
