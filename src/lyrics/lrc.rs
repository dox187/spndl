//! LRC and plain-text parsing (L1). Pure functions, no I/O.

use super::{LyricLine, Lyrics};

/// Metadata tag keys that never carry lyric text.
const TAG_KEYS: &[&str] = &[
    "ar", "ti", "al", "au", "by", "la", "length", "offset", "re", "ve", "tool", "id", "lr", "#",
];

/// Parse a stamp body such as `01:23.45`, `01:23.456`, `01:23` or `1:23:45`
/// (the fraction may also follow a second colon) into milliseconds.
/// One fraction digit counts as tenths, two as hundredths, three as
/// milliseconds; extra digits are truncated.
fn parse_stamp(inner: &str) -> Option<u64> {
    let (min, rest) = inner.split_once(':')?;
    let (sec, frac) = match rest.find(['.', ':']) {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let all_digits = |s: &str, max: usize| {
        !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit())
    };
    if !all_digits(min, 6) || !all_digits(sec, 4) {
        return None;
    }
    let ms = match frac {
        None => 0,
        Some(f) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let digits: Vec<u64> = f.bytes().take(3).map(|b| (b - b'0') as u64).collect();
            let mut v = 0;
            for i in 0..3 {
                v = v * 10 + digits.get(i).copied().unwrap_or(0);
            }
            v
        }
    };
    let m: u64 = min.parse().ok()?;
    let s: u64 = sec.parse().ok()?;
    Some((m * 60 + s) * 1000 + ms)
}

/// Strip the leading `[..]` stamps of a line. Returns the stamps in ms and
/// the remaining text (untrimmed at the end).
fn leading_stamps(line: &str) -> (Vec<u64>, &str) {
    let mut stamps = Vec::new();
    let mut rest = line.trim_start();
    while let Some(body) = rest.strip_prefix('[') {
        let Some(end) = body.find(']') else { break };
        match parse_stamp(&body[..end]) {
            Some(ms) => {
                stamps.push(ms);
                rest = body[end + 1..].trim_start();
            }
            None => break,
        }
    }
    (stamps, rest)
}

/// Remove `<mm:ss.xx>` word marks and tidy the whitespace they leave behind.
fn strip_word_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut stripped = false;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        match after.find('>') {
            Some(end) if parse_stamp(&after[..end]).is_some() => {
                out.push_str(&rest[..start]);
                rest = &after[end + 1..];
                stripped = true;
            }
            _ => {
                out.push_str(&rest[..=start]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    if stripped {
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        out.trim().to_string()
    }
}

/// `Some((key, value))` when the whole line is a `[key:value]` metadata tag.
fn metadata_tag(line: &str) -> Option<(&str, &str)> {
    let inner = line.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (key, value) = inner.split_once(':')?;
    let key = key.trim();
    TAG_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(key))
        .then_some((key, value.trim()))
}

/// The `[offset:±ms]` value of the file, if any.
fn find_offset(src: &str) -> Option<i64> {
    src.lines().find_map(|l| {
        let (key, value) = metadata_tag(l)?;
        if !key.eq_ignore_ascii_case("offset") {
            return None;
        }
        value.trim_start_matches('+').trim().parse::<i64>().ok()
    })
}

fn clean_src(src: &str) -> &str {
    src.strip_prefix('\u{feff}').unwrap_or(src)
}

/// Parse LRC text into timed lyrics: `[mm:ss.xx]`, `[mm:ss.xxx]`, `[mm:ss]`,
/// several stamps per line, `[offset:]` applied to `at_ms`, metadata tags and
/// `<mm:ss.xx>` word marks dropped, sorted by time, empty-text lines kept.
/// `synced` is true when at least one timed line was found.
///
/// The `[offset:N]` tag follows the usual LRC convention: a positive value
/// makes the lyrics appear earlier, so `at_ms = stamp - N`, clamped at 0.
/// The offset is baked into `at_ms`; `Lyrics::offset_ms` stays 0 (it is the
/// track's own user offset, set by the caller). Lines without a stamp are
/// dropped when the file has at least one stamp; a file with no stamps at all
/// is treated like [`plain`].
pub fn parse(src: &str) -> Lyrics {
    let src = clean_src(src);
    let offset = find_offset(src).unwrap_or(0);
    let mut lines: Vec<LyricLine> = Vec::new();
    for raw in src.lines() {
        let (stamps, text) = leading_stamps(raw);
        if stamps.is_empty() {
            continue;
        }
        let text = strip_word_marks(text);
        for ms in stamps {
            let at = (ms as i64 - offset).clamp(0, u32::MAX as i64) as u32;
            lines.push(LyricLine {
                at_ms: Some(at),
                text: text.clone(),
            });
        }
    }
    if lines.is_empty() {
        return plain(src);
    }
    lines.sort_by_key(|l| l.at_ms);
    Lyrics {
        lines,
        synced: true,
        offset_ms: 0,
        source: String::new(),
    }
}

/// Plain (untimed) text: one `LyricLine` per input line, `at_ms = None`,
/// `synced = false`. Lines are trimmed, trailing blank lines are dropped,
/// blank lines inside are kept as empty text.
pub fn plain(src: &str) -> Lyrics {
    let mut lines: Vec<LyricLine> = clean_src(src)
        .lines()
        .map(|l| LyricLine {
            at_ms: None,
            text: l.trim().to_string(),
        })
        .collect();
    while lines.last().is_some_and(|l| l.text.is_empty()) {
        lines.pop();
    }
    Lyrics {
        lines,
        synced: false,
        offset_ms: 0,
        source: String::new(),
    }
}

/// LRC text with every tag and timestamp removed, for when only the plain
/// form can be used. Lines are joined with `\n`. Leading and trailing blank
/// lines are dropped; metadata tag lines are removed.
pub fn strip_to_plain(src: &str) -> String {
    let src = clean_src(src);
    let has_stamps = src.lines().any(|l| !leading_stamps(l).0.is_empty());
    let mut out: Vec<String> = Vec::new();
    for raw in src.lines() {
        let (stamps, text) = leading_stamps(raw);
        if stamps.is_empty() && (has_stamps || metadata_tag(raw).is_some()) {
            continue;
        }
        out.push(strip_word_marks(text));
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    let skip = out.iter().take_while(|l| l.is_empty()).count();
    out[skip..].join("\n")
}

/// Index of the last line with `at_ms <= pos_ms` by `partition_point`.
/// `None` before the first line, for an empty slice, for a negative position,
/// or when the lines are untimed.
pub fn current_line(lines: &[LyricLine], pos_ms: i64) -> Option<usize> {
    if pos_ms < 0 {
        return None;
    }
    let n = lines.partition_point(|l| l.at_ms.is_some_and(|t| i64::from(t) <= pos_ms));
    n.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(l: &Lyrics) -> Vec<&str> {
        l.lines.iter().map(|x| x.text.as_str()).collect()
    }
    fn times(l: &Lyrics) -> Vec<Option<u32>> {
        l.lines.iter().map(|x| x.at_ms).collect()
    }

    #[test]
    fn stamp_forms() {
        let l = parse("[00:16.64] a\n[01:02.345] b\n[02:03] c\n[00:05.5] d");
        assert!(l.synced);
        assert_eq!(
            times(&l),
            vec![Some(5500), Some(16640), Some(62345), Some(123000)]
        );
        assert_eq!(texts(&l), vec!["d", "a", "b", "c"]);
        assert_eq!(l.offset_ms, 0);
        assert_eq!(l.source, "");
    }

    #[test]
    fn long_minutes() {
        let l = parse("[100:00.00] late");
        assert_eq!(times(&l), vec![Some(6_000_000)]);
    }

    #[test]
    fn several_stamps_per_line() {
        let l = parse("[00:10.00][00:50.00] chorus\n[00:30.00] verse");
        assert_eq!(texts(&l), vec!["chorus", "verse", "chorus"]);
        assert_eq!(times(&l), vec![Some(10_000), Some(30_000), Some(50_000)]);
    }

    #[test]
    fn metadata_tags_dropped() {
        let l =
            parse("[ar:Artist]\n[ti:Title]\n[al:Album]\n[by:me]\n[length:03:20]\n[00:01.00] hi");
        assert_eq!(texts(&l), vec!["hi"]);
    }

    #[test]
    fn offset_positive_makes_lyrics_earlier() {
        let l = parse("[offset:+500]\n[00:01.00] a\n[00:00.20] b");
        assert_eq!(times(&l), vec![Some(0), Some(500)]);
        assert_eq!(texts(&l), vec!["b", "a"]);
        assert_eq!(l.offset_ms, 0);
    }

    #[test]
    fn offset_negative_makes_lyrics_later() {
        let l = parse("[offset: -250]\n[00:01.00] a");
        assert_eq!(times(&l), vec![Some(1250)]);
    }

    #[test]
    fn offset_bad_value_ignored() {
        let l = parse("[offset:abc]\n[00:01.00] a");
        assert_eq!(times(&l), vec![Some(1000)]);
    }

    #[test]
    fn word_marks_stripped() {
        let l = parse("[00:01.00] <00:01.00>Hello <00:01.50>big <00:02.00>world");
        assert_eq!(texts(&l), vec!["Hello big world"]);
        let l = parse("[00:01.00]<00:01.00>a <00:01.50> b");
        assert_eq!(texts(&l), vec!["a b"]);
    }

    #[test]
    fn angle_brackets_that_are_not_marks_stay() {
        let l = parse("[00:01.00] 1 < 2 and <3> ok");
        assert_eq!(texts(&l), vec!["1 < 2 and <3> ok"]);
    }

    #[test]
    fn unsorted_input_is_sorted_stably() {
        let l = parse("[00:30.00] c\n[00:10.00] a\n[00:10.00] a2\n[00:20.00] b");
        assert_eq!(texts(&l), vec!["a", "a2", "b", "c"]);
    }

    #[test]
    fn empty_text_lines_kept() {
        let l = parse("[00:01.00] a\n[00:05.00]\n[00:06.00]   \n[00:09.00] b");
        assert_eq!(texts(&l), vec!["a", "", "", "b"]);
        assert!(l.lines.iter().all(|x| x.at_ms.is_some()));
    }

    #[test]
    fn crlf_and_bom_tolerated() {
        let l = parse("\u{feff}[ar:x]\r\n[00:01.00] a\r\n[00:02.00] b\r\n");
        assert_eq!(texts(&l), vec!["a", "b"]);
        assert_eq!(times(&l), vec![Some(1000), Some(2000)]);
    }

    #[test]
    fn untimed_lines_dropped_in_timed_file() {
        let l = parse("intro text\n[00:01.00] a\nstray\n[00:02.00] b");
        assert_eq!(texts(&l), vec!["a", "b"]);
    }

    #[test]
    fn no_stamps_behaves_like_plain() {
        let l = parse("one\ntwo\n\nthree\n\n");
        assert!(!l.synced);
        assert_eq!(texts(&l), vec!["one", "two", "", "three"]);
        assert!(l.lines.iter().all(|x| x.at_ms.is_none()));
        assert_eq!(parse(""), plain(""));
    }

    #[test]
    fn text_is_trimmed() {
        let l = parse("[00:01.00]    spaced out   ");
        assert_eq!(texts(&l), vec!["spaced out"]);
    }

    #[test]
    fn plain_basics() {
        let l = plain("a\r\n\r\nb  \r\n\r\n\r\n");
        assert!(!l.synced);
        assert_eq!(texts(&l), vec!["a", "", "b"]);
        assert!(plain("").lines.is_empty());
        assert!(plain("\n\n").lines.is_empty());
    }

    #[test]
    fn strip_to_plain_removes_everything() {
        let src = "[ar:A]\n[offset:100]\n[00:00.00]\n[00:01.00] <00:01.00>Hello <00:01.50>you\n[00:05.00][00:09.00] again\n[00:10.00]\n[00:11.00] end\n[00:12.00]\n";
        assert_eq!(strip_to_plain(src), "Hello you\nagain\n\nend");
    }

    #[test]
    fn strip_to_plain_without_stamps() {
        assert_eq!(
            strip_to_plain("[ti:T]\nfoo\n[Chorus]\nbar\n"),
            "foo\n[Chorus]\nbar"
        );
        assert_eq!(strip_to_plain(""), "");
    }

    #[test]
    fn current_line_edges() {
        let l = parse("[00:01.00] a\n[00:02.00] b\n[00:04.00] c");
        let ls = &l.lines;
        assert_eq!(current_line(ls, 0), None);
        assert_eq!(current_line(ls, 999), None);
        assert_eq!(current_line(ls, 1000), Some(0));
        assert_eq!(current_line(ls, 1999), Some(0));
        assert_eq!(current_line(ls, 2000), Some(1));
        assert_eq!(current_line(ls, 3999), Some(1));
        assert_eq!(current_line(ls, 4000), Some(2));
        assert_eq!(current_line(ls, 999_999), Some(2));
        assert_eq!(current_line(ls, -5), None);
        assert_eq!(current_line(&[], 1000), None);
    }

    #[test]
    fn current_line_at_zero_and_duplicates() {
        let l = parse("[00:00.00] a\n[00:00.00] b\n[00:01.00] c");
        assert_eq!(current_line(&l.lines, 0), Some(1));
        assert_eq!(current_line(&l.lines, -1), None);
    }

    #[test]
    fn current_line_untimed_is_none() {
        let l = plain("a\nb\nc");
        assert_eq!(current_line(&l.lines, 5000), None);
    }

    #[test]
    fn lyrics_method_delegates() {
        let l = parse("[00:01.00] a\n[00:02.00] b");
        assert_eq!(l.current_line(1500), Some(0));
    }
}
