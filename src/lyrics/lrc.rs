//! LRC and plain-text parsing (L1). Pure functions, no I/O.

use super::{LyricLine, Lyrics};

/// Parse LRC text into timed lyrics: `[mm:ss.xx]`, `[mm:ss.xxx]`, `[mm:ss]`,
/// several stamps per line, `[offset:]` applied to `at_ms`, metadata tags and
/// `<mm:ss.xx>` word marks dropped, sorted by time, empty-text lines kept.
/// `synced` is true when at least one timed line was found.
pub fn parse(_src: &str) -> Lyrics {
    Lyrics::default()
}

/// Plain (untimed) text: one `LyricLine` per input line, `at_ms = None`,
/// `synced = false`.
pub fn plain(_src: &str) -> Lyrics {
    Lyrics::default()
}

/// LRC text with every tag and timestamp removed, for when only the plain
/// form can be used. Lines are joined with `\n`.
pub fn strip_to_plain(src: &str) -> String {
    src.to_string()
}

/// Index of the last line with `at_ms <= pos_ms` by `partition_point`.
/// `None` before the first line, for an empty slice, or when the lines are
/// untimed.
pub fn current_line(_lines: &[LyricLine], _pos_ms: i64) -> Option<usize> {
    None
}
