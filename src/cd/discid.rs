//! Disc-ID computation: MusicBrainz (SHA-1, per the spec at
//! <https://musicbrainz.org/doc/Disc_ID_Calculation>) and classic CDDB.
//! Implemented directly so we don't need libdiscid.

use sha1::{Digest, Sha1};

use super::LBA_OFFSET;

/// MusicBrainz disc ID from the TOC.
///
/// `track_lbas` are the raw start LBAs (track 1 usually 0); the standard +150
/// lead-in offset is added here, matching what libdiscid does.
pub fn musicbrainz_disc_id(first: u8, last: u8, lead_out_lba: u32, track_lbas: &[u32]) -> String {
    let mut offsets = [0u32; 100];
    offsets[0] = lead_out_lba + LBA_OFFSET;
    for (i, &lba) in track_lbas.iter().enumerate() {
        let n = first as usize + i;
        if (1..100).contains(&n) {
            offsets[n] = lba + LBA_OFFSET;
        }
    }

    let mut text = String::with_capacity(4 + 100 * 8);
    text.push_str(&format!("{:02X}", first));
    text.push_str(&format!("{:02X}", last));
    for off in offsets {
        text.push_str(&format!("{:08X}", off));
    }

    let digest = Sha1::digest(text.as_bytes());
    b64_musicbrainz(&digest)
}

/// RFC 4648 base64, with MusicBrainz's URL-safe substitutions:
/// '+' -> '.', '/' -> '_', '=' -> '-'.
fn b64_musicbrainz(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        } else {
            out.push('-');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        } else {
            out.push('-');
        }
    }
    out
}

/// Classic CDDB disc id (for the gnudb fallback lookup).
pub fn cddb_disc_id(track_lbas: &[u32], lead_out_lba: u32) -> u32 {
    fn digit_sum(mut n: u32) -> u32 {
        let mut s = 0;
        while n > 0 {
            s += n % 10;
            n /= 10;
        }
        s
    }
    if track_lbas.is_empty() {
        return 0;
    }
    let n: u32 = track_lbas
        .iter()
        .map(|&lba| digit_sum((lba + LBA_OFFSET) / 75))
        .sum();
    let total = (lead_out_lba + LBA_OFFSET) / 75 - (track_lbas[0] + LBA_OFFSET) / 75;
    ((n % 0xff) << 24) | (total << 8) | track_lbas.len() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    // The worked example from the MusicBrainz Disc ID documentation / libdiscid:
    // TOC "1 6 95462 150 15363 32314 46592 63414 80489" (values already +150).
    #[test]
    fn musicbrainz_spec_vector() {
        let plus150 = [150u32, 15363, 32314, 46592, 63414, 80489];
        let raw: Vec<u32> = plus150.iter().map(|o| o - 150).collect();
        let id = musicbrainz_disc_id(1, 6, 95462 - 150, &raw);
        assert_eq!(id, "49HHV7Eb8UKF3aQiNmu1GR8vKTY-");
    }

    #[test]
    fn b64_padding_shape() {
        // SHA-1 is 20 bytes -> 28 chars, exactly one '-' pad.
        let id = musicbrainz_disc_id(1, 1, 10000, &[0]);
        assert_eq!(id.len(), 28);
        assert!(id.ends_with('-'));
        assert!(!id.contains('+') && !id.contains('/') && !id.contains('='));
    }

    #[test]
    fn cddb_low_byte_is_track_count() {
        let id = cddb_disc_id(&[0, 15213, 32164], 95312);
        assert_eq!(id & 0xff, 3);
    }
}
