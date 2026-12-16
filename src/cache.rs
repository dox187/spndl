//! Cache locations under `~/.cache/spndl/` and the shared file-name clean-up.
//!
//! - disc metadata: `<disc_id>.json`
//! - lyrics: `lyrics/<disc_id>/<NN>.json` (NN = two-digit track number)
//! - cover: `covers/<disc_id>.jpg`
//!
//! Every function has a `*_in(root, ..)` form taking the cache root, so tests
//! use a temp dir and never touch the real cache.

// Callers land in later phases (lyrics, cover); drop this allow once they do.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Replace everything but ASCII letters, digits, `.`, `_` and `-` with `_`, so
/// an ID can never escape the cache directory or contain a separator.
pub fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `~/.cache/spndl`, or `None` when the platform has no cache directory.
pub fn root() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("spndl"))
}

pub fn disc_meta_path_in(root: &Path, disc_id: &str) -> PathBuf {
    root.join(format!("{}.json", sanitize(disc_id)))
}

pub fn lyrics_path_in(root: &Path, disc_id: &str, track_no: u32) -> PathBuf {
    root.join("lyrics")
        .join(sanitize(disc_id))
        .join(format!("{track_no:02}.json"))
}

pub fn cover_path_in(root: &Path, disc_id: &str) -> PathBuf {
    root.join("covers")
        .join(format!("{}.jpg", sanitize(disc_id)))
}

pub fn disc_meta_path(disc_id: &str) -> Option<PathBuf> {
    Some(disc_meta_path_in(&root()?, disc_id))
}

/// `track_no` is the 1-based track number on the disc.
pub fn lyrics_path(disc_id: &str, track_no: u32) -> Option<PathBuf> {
    Some(lyrics_path_in(&root()?, disc_id, track_no))
}

pub fn cover_path(disc_id: &str) -> Option<PathBuf> {
    Some(cover_path_in(&root()?, disc_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_safe_characters_only() {
        assert_eq!(sanitize("Abc._-9"), "Abc._-9");
        assert_eq!(sanitize("../etc/passwd"), ".._etc_passwd");
        assert_eq!(sanitize("a b\\c"), "a_b_c");
    }

    #[test]
    fn paths_follow_the_layout() {
        let r = Path::new("/c/spndl");
        assert_eq!(disc_meta_path_in(r, "X-1"), Path::new("/c/spndl/X-1.json"));
        assert_eq!(
            lyrics_path_in(r, "X-1", 3),
            Path::new("/c/spndl/lyrics/X-1/03.json")
        );
        assert_eq!(
            lyrics_path_in(r, "X-1", 12),
            Path::new("/c/spndl/lyrics/X-1/12.json")
        );
        assert_eq!(
            cover_path_in(r, "X-1"),
            Path::new("/c/spndl/covers/X-1.jpg")
        );
    }

    #[test]
    fn hostile_ids_stay_inside_the_root() {
        let r = Path::new("/c/spndl");
        assert!(lyrics_path_in(r, "../../x", 1).starts_with(r));
        assert!(cover_path_in(r, "a/b").starts_with(r));
    }
}
