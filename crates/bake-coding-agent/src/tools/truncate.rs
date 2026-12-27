//! Pi's byte- and line-limited tool output, from `src/core/tools/truncate.ts`
//! (v1.12.0 `145f6b3a1f9239e82e587ad60a17290227ae1b55`; see the crate's `NOTICE`).
//!
//! Line counting ignores a final newline. Byte limits count UTF-8, while
//! [`truncate_line`] and [`slice_head`] count UTF-16 code units as Pi's
//! JavaScript does, never splitting a surrogate pair (v1.5.2).

use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_LINES: usize = 2000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
pub const GREP_MAX_LINE_LENGTH: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TruncationOptions {
    pub max_lines: usize,
    pub max_bytes: usize,
}

impl Default for TruncationOptions {
    fn default() -> Self {
        Self {
            max_lines: DEFAULT_MAX_LINES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TruncatedBy {
    Lines,
    Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TruncationResult {
    pub content: String,
    pub truncated: bool,
    pub truncated_by: Option<TruncatedBy>,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub output_lines: usize,
    pub output_bytes: usize,
    /// Whether the first output line was partially truncated: an over-long line
    /// at the end, possibly followed by blank lines (only for tail truncation).
    pub last_line_partial: bool,
    pub first_line_exceeds_limit: bool,
    pub max_lines: usize,
    pub max_bytes: usize,
}

fn lines(content: &str) -> impl DoubleEndedIterator<Item = &str> {
    // `str::lines` also removes CR in CRLF, which Pi preserves here.
    content.split_terminator('\n')
}

fn is_blank_line(line: &str) -> bool {
    line.trim().is_empty()
}

pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else {
        let (unit, suffix) = if bytes < 1024 * 1024 {
            (1024u128, "KB")
        } else {
            (1024 * 1024, "MB")
        };
        // JavaScript's toFixed rounds positive ties upward, not to even.
        let tenths = (bytes as u128 * 10 + unit / 2) / unit;
        format!(
            "{}.{suffix_digit}{suffix}",
            tenths / 10,
            suffix_digit = tenths % 10
        )
    }
}

fn initial(content: &str, options: TruncationOptions) -> TruncationResult {
    let total_lines = lines(content).count();
    let truncated = total_lines > options.max_lines || content.len() > options.max_bytes;
    TruncationResult {
        content: String::new(),
        truncated,
        truncated_by: truncated.then_some(TruncatedBy::Lines),
        total_lines,
        total_bytes: content.len(),
        output_lines: 0,
        output_bytes: 0,
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines: options.max_lines,
        max_bytes: options.max_bytes,
    }
}

fn unchanged(mut result: TruncationResult, content: &str) -> TruncationResult {
    result.content = content.to_owned();
    result.output_bytes = result.total_bytes;
    result.output_lines = result.total_lines;
    result
}

/// Keep complete lines from the beginning. An overlong first line returns
/// empty content with `first_line_exceeds_limit`, even with a zero line limit.
pub fn truncate_head(content: &str, options: TruncationOptions) -> TruncationResult {
    let mut result = initial(content, options);
    if !result.truncated {
        return unchanged(result, content);
    }
    if lines(content)
        .next()
        .is_some_and(|line| line.len() > options.max_bytes)
    {
        result.truncated_by = Some(TruncatedBy::Bytes);
        result.first_line_exceeds_limit = true;
        return result;
    }
    for line in lines(content).take(options.max_lines) {
        let separator = usize::from(result.output_lines > 0);
        if line.len().saturating_add(separator) > options.max_bytes - result.output_bytes {
            result.truncated_by = Some(TruncatedBy::Bytes);
            break;
        }
        if separator > 0 {
            result.content.push('\n');
        }
        result.content.push_str(line);
        result.output_lines += 1;
        result.output_bytes = result.content.len();
    }
    result
}

/// Keep complete lines from the end. If the last non-blank line (with nothing
/// or only blank lines after it) exceeds the byte limit, keep its UTF-8-safe
/// suffix and set `last_line_partial`.
pub fn truncate_tail(content: &str, options: TruncationOptions) -> TruncationResult {
    let mut result = initial(content, options);
    if !result.truncated {
        return unchanged(result, content);
    }
    let mut kept: Vec<&str> = Vec::new();
    for line in lines(content).rev().take(options.max_lines) {
        let separator = usize::from(!kept.is_empty());
        if line.len().saturating_add(separator) > options.max_bytes - result.output_bytes {
            result.truncated_by = Some(TruncatedBy::Bytes);
            // Edge case (Pi 1.6.0 #12062): if this line exceeds the limit and
            // nothing or only blank lines come after it, take the end of the
            // line (partial) so the output is not just the blank lines.
            let remaining_bytes = options
                .max_bytes
                .saturating_sub(result.output_bytes)
                .saturating_sub(separator);
            if kept.is_empty()
                || (!is_blank_line(line)
                    && kept.iter().all(|kept_line| is_blank_line(kept_line))
                    && remaining_bytes > 0)
            {
                let mut start = line.len().saturating_sub(remaining_bytes);
                while !line.is_char_boundary(start) {
                    start += 1;
                }
                let truncated_line = &line[start..];
                kept.push(truncated_line);
                result.output_bytes += separator + truncated_line.len();
                result.last_line_partial = true;
            }
            break;
        }
        kept.push(line);
        result.output_bytes += separator + line.len();
    }
    // Pi gives the line limit precedence even when a partial line hit bytes.
    if kept.len() >= options.max_lines && result.output_bytes <= options.max_bytes {
        result.truncated_by = Some(TruncatedBy::Lines);
    }
    result.output_lines = kept.len();
    kept.reverse();
    result.content = kept.join("\n");
    result
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineTruncationResult {
    pub text: String,
    pub was_truncated: bool,
}

/// Pi v1.5.2's `sliceHead`: at most the first `max_units` UTF-16 code
/// units of `text`, one fewer when the cut would split a surrogate pair, so
/// the character is left out whole.
pub fn slice_head(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > max_units {
            return &text[..index];
        }
    }
    text
}

/// Pi's grep-line shortening, which counts UTF-16 code units and leaves out
/// a character whose surrogate pair the cut would split (v1.5.2).
pub fn truncate_line(line: &str, max_chars: usize) -> LineTruncationResult {
    if line.encode_utf16().count() <= max_chars {
        return LineTruncationResult {
            text: line.to_owned(),
            was_truncated: false,
        };
    }
    LineTruncationResult {
        text: format!("{}... [truncated]", slice_head(line, max_chars)),
        was_truncated: true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddleTruncationResult {
    pub content: String,
    pub truncated: bool,
    /// Unicode scalar values omitted, as Pi's `Array.from(text).length` counts.
    pub removed_chars: usize,
    pub total_bytes: usize,
    pub total_lines: usize,
}

/// Keep half the byte allowance at each end, with Pi's omission marker.
/// The marker is additional to `max_bytes`; cuts never split UTF-8 characters.
pub fn truncate_middle(content: &str, max_bytes: usize) -> MiddleTruncationResult {
    let mut result = MiddleTruncationResult {
        content: content.to_owned(),
        truncated: false,
        removed_chars: 0,
        total_bytes: content.len(),
        total_lines: lines(content).count(),
    };
    if content.len() <= max_bytes {
        return result;
    }
    let mut head_end = max_bytes / 2;
    while !content.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = content.len() - (max_bytes - max_bytes / 2);
    while !content.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    result.truncated = true;
    result.removed_chars = content[head_end..tail_start].chars().count();
    result.content = format!(
        "{}…{} chars truncated…{}",
        &content[..head_end],
        result.removed_chars,
        &content[tail_start..]
    );
    result
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// Tool output: short and long lines of ASCII, multibyte, and
    /// astral-plane text, blank lines, and CR before LF, with or without a
    /// final newline.
    fn output() -> impl Strategy<Value = String> {
        let line = prop_oneof![
            "[a-z \t\r]{0,6}",
            "[a-z\u{e9}\u{4e2d}\u{1F600}]{0,12}",
            "x{40,90}",
        ];
        (prop::collection::vec(line, 0..12), any::<bool>()).prop_map(|(lines, newline)| {
            let mut text = lines.join("\n");
            if newline {
                text.push('\n');
            }
            text
        })
    }

    fn options() -> impl Strategy<Value = TruncationOptions> {
        (0..12usize, 0..120usize).prop_map(|(max_lines, max_bytes)| TruncationOptions {
            max_lines,
            max_bytes,
        })
    }

    /// The facts every result reports about its input.
    fn check_totals(
        result: &TruncationResult,
        content: &str,
        options: TruncationOptions,
    ) -> Result<(), TestCaseError> {
        let total_lines = lines(content).count();
        prop_assert_eq!(result.total_lines, total_lines);
        prop_assert_eq!(result.total_bytes, content.len());
        prop_assert_eq!(
            result.truncated,
            total_lines > options.max_lines || content.len() > options.max_bytes
        );
        prop_assert_eq!(result.truncated_by.is_some(), result.truncated);
        prop_assert_eq!(result.output_bytes, result.content.len());
        if !result.truncated {
            prop_assert_eq!(&result.content, content);
            prop_assert_eq!(result.output_lines, total_lines);
        } else {
            prop_assert!(result.content.len() <= options.max_bytes);
            prop_assert!(result.output_lines <= options.max_lines);
        }
        Ok(())
    }

    const EMOJI: &str = "\u{1F600}";

    // Pi v1.5.2 `truncate-surrogates.test.ts` (#7121, #11757).
    #[test]
    fn truncate_line_does_not_cut_an_emoji_in_half_at_the_limit() {
        let line = format!("{}{EMOJI}tail", "a".repeat(499));
        let cut = truncate_line(&line, 500);
        assert!(cut.was_truncated);
        assert_eq!(cut.text, format!("{}... [truncated]", "a".repeat(499)));
    }

    #[test]
    fn truncate_line_keeps_an_emoji_that_ends_exactly_at_the_limit() {
        let line = format!("{}{EMOJI}tail", "a".repeat(498));
        assert_eq!(
            truncate_line(&line, 500).text,
            format!("{}{EMOJI}... [truncated]", "a".repeat(498))
        );
    }

    #[test]
    fn slice_head_never_splits_a_pair() {
        let text = format!("{EMOJI}x{EMOJI}");
        let length = text.encode_utf16().count();
        for units in 0..=length + 1 {
            let head = slice_head(&text, units);
            assert!(text.starts_with(head));
            assert!(
                head.encode_utf16().count() + 1 >= units.min(length),
                "{units}"
            );
        }
    }

    #[test]
    fn slice_head_matches_slice_on_text_without_surrogates() {
        assert_eq!(slice_head("abcdef", 3), "abc");
        assert_eq!(slice_head("abc", 10), "abc");
        assert_eq!(slice_head("abc", 0), "");
    }

    // Pi v1.6.0 #12062: overlong line followed by blank lines keeps the
    // UTF-8-safe tail of the overlong line plus the trailing blank lines.
    #[test]
    fn tail_truncation_keeps_overlong_line_before_blank_lines() {
        let overlong = format!("{}END", "a".repeat(200));
        let content = format!("{overlong}\n\n   \n");
        let result = truncate_tail(
            &content,
            TruncationOptions {
                max_lines: 100,
                max_bytes: 50,
            },
        );
        assert!(result.truncated);
        assert!(result.last_line_partial);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
        assert_eq!(result.output_lines, 3);
        assert!(result.content.ends_with("END\n\n   "));
        assert!(result.content.len() <= 50);

        // Multi-byte UTF-8 boundary is respected when taking the partial suffix.
        let utf8_overlong = "é".repeat(50);
        let utf8_content = format!("{utf8_overlong}\n\n");
        let utf8_result = truncate_tail(
            &utf8_content,
            TruncationOptions {
                max_lines: 100,
                max_bytes: 10,
            },
        );
        assert!(utf8_result.last_line_partial);
        assert_eq!(utf8_result.output_lines, 2);
        assert_eq!(utf8_result.content, format!("{}\n", "é".repeat(4)));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        // Pi's `sliceHead`: the longest prefix of at most `units` UTF-16
        // code units that ends between characters, one unit short of
        // `units` only where the cut would split a pair.
        #[test]
        fn slice_head_is_the_longest_whole_character_prefix(
            text in "[a-z\u{e9}\u{4e2d}\u{1F600}\u{10FFFF}]{0,12}",
            units in 0..30usize,
        ) {
            let head = slice_head(&text, units);
            prop_assert!(text.starts_with(head));
            let kept = head.encode_utf16().count();
            prop_assert!(kept <= units);
            let next = text[head.len()..].chars().next();
            match next {
                None => prop_assert_eq!(head, text.as_str()),
                Some(next) => {
                    prop_assert!(kept + next.len_utf16() > units);
                    prop_assert!(kept + 1 >= units);
                }
            }
        }

        #[test]
        fn head_truncation_keeps_the_most_whole_lines_that_fit_from_the_start(
            content in output(),
            options in options(),
        ) {
            let result = truncate_head(&content, options);
            check_totals(&result, &content, options)?;
            if !result.truncated {
                return Ok(());
            }
            let all: Vec<&str> = lines(&content).collect();
            let first_too_long = all.first().is_some_and(|line| line.len() > options.max_bytes);
            prop_assert_eq!(result.first_line_exceeds_limit, first_too_long);
            prop_assert!(!result.last_line_partial);
            if first_too_long {
                prop_assert_eq!(result.content.as_str(), "");
                prop_assert_eq!(result.output_lines, 0);
                prop_assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
                return Ok(());
            }
            prop_assert!(result.output_lines <= options.max_lines);
            prop_assert_eq!(&result.content, &all[..result.output_lines].join("\n"));
            let room = options.max_lines.min(all.len());
            if result.output_lines < room {
                // The next line did not fit in the bytes left.
                let next = all[result.output_lines];
                let separator = usize::from(result.output_lines > 0);
                prop_assert!(result.output_bytes + separator + next.len() > options.max_bytes);
                prop_assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
            }
        }

        #[test]
        fn tail_truncation_keeps_the_most_whole_lines_that_fit_from_the_end(
            content in output(),
            options in options(),
        ) {
            let result = truncate_tail(&content, options);
            check_totals(&result, &content, options)?;
            prop_assert!(!result.first_line_exceeds_limit);
            if !result.truncated {
                return Ok(());
            }
            let all: Vec<&str> = lines(&content).collect();
            prop_assert!(result.output_lines <= options.max_lines);
            if result.last_line_partial {
                // Either the last line alone was too long, or a non-blank
                // overlong line was followed only by blank lines: the first
                // output line is its UTF-8-safe suffix fitting in the
                // remaining byte budget.
                prop_assert!(result.output_lines >= 1);
                let out_lines: Vec<&str> = result.content.split('\n').collect();
                prop_assert_eq!(out_lines.len(), result.output_lines);
                let tail_start = all.len() - result.output_lines;
                let source = all[tail_start];
                let trailing_blanks = &all[tail_start + 1..];
                prop_assert_eq!(&out_lines[1..], trailing_blanks);
                if !trailing_blanks.is_empty() {
                    prop_assert!(!is_blank_line(source));
                    prop_assert!(trailing_blanks.iter().all(|line| is_blank_line(line)));
                }
                let partial = out_lines[0];
                prop_assert!(source.ends_with(partial));
                let trailing_bytes: usize = trailing_blanks
                    .iter()
                    .map(|line| line.len() + 1)
                    .sum();
                let remaining = options.max_bytes.saturating_sub(trailing_bytes);
                let cut = source.len() - partial.len();
                let shortest = source[..cut]
                    .chars()
                    .next_back()
                    .is_none_or(|ch| partial.len() + ch.len_utf8() > remaining);
                prop_assert!(shortest);
                return Ok(());
            }
            let kept = &all[all.len() - result.output_lines..];
            prop_assert_eq!(&result.content, &kept.join("\n"));
            let room = options.max_lines.min(all.len());
            if result.output_lines < room {
                let next = all[all.len() - result.output_lines - 1];
                let separator = usize::from(result.output_lines > 0);
                prop_assert!(result.output_bytes + separator + next.len() > options.max_bytes);
                prop_assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
            }
        }

        #[test]
        fn middle_truncation_keeps_a_head_and_tail_within_half_the_bytes_each(
            content in output(),
            max_bytes in 0..120usize,
        ) {
            let result = truncate_middle(&content, max_bytes);
            prop_assert_eq!(result.total_bytes, content.len());
            prop_assert_eq!(result.total_lines, lines(&content).count());
            prop_assert_eq!(result.truncated, content.len() > max_bytes);
            if !result.truncated {
                prop_assert_eq!(&result.content, &content);
                prop_assert_eq!(result.removed_chars, 0);
                return Ok(());
            }
            let marker = format!("…{} chars truncated…", result.removed_chars);
            let (head_room, tail_room) = (max_bytes / 2, max_bytes - max_bytes / 2);
            // Some head and tail of the content, around the marker.
            let found = (0..=head_room.min(content.len()))
                .filter(|&head| content.is_char_boundary(head))
                .find_map(|head| {
                    let tail = result.content.len().checked_sub(head + marker.len())?;
                    let tail_start = content.len().checked_sub(tail)?;
                    let rebuilt = format!("{}{marker}{}", &content[..head], content.get(tail_start..)?);
                    (rebuilt == result.content).then_some((head, tail_start))
                });
            let Some((head, tail_start)) = found else {
                return Err(TestCaseError::fail(format!("{:?} is not a head and tail of {content:?}", result.content)));
            };
            prop_assert!(content.len() - tail_start <= tail_room);
            prop_assert!(head <= tail_start);
            prop_assert_eq!(result.removed_chars, content[head..tail_start].chars().count());
            // Neither end could keep another character.
            let head_full = content[head..]
                .chars()
                .next()
                .is_none_or(|ch| head + ch.len_utf8() > head_room);
            let tail_full = content[..tail_start]
                .chars()
                .next_back()
                .is_none_or(|ch| content.len() - tail_start + ch.len_utf8() > tail_room);
            prop_assert!(head_full && tail_full);
        }

        #[test]
        fn line_truncation_keeps_the_utf16_limit_in_whole_characters_and_marks_the_cut(
            line in "[a-z\u{e9}\u{4e2d}\u{1F600}]{0,20}",
            max_chars in 0..24usize,
        ) {
            let result = truncate_line(&line, max_chars);
            let units = line.encode_utf16().count();
            prop_assert_eq!(result.was_truncated, units > max_chars);
            if !result.was_truncated {
                prop_assert_eq!(&result.text, &line);
                return Ok(());
            }
            let kept = result.text.strip_suffix("... [truncated]");
            prop_assert!(kept.is_some(), "{:?} has no marker", result.text);
            let kept = kept.unwrap_or_default();
            // A cut through a surrogate pair leaves the character out, one
            // unit short of the limit.
            prop_assert_eq!(kept, slice_head(&line, max_chars));
            let kept_units = kept.encode_utf16().count();
            prop_assert!(kept_units == max_chars || kept_units + 1 == max_chars);
            prop_assert!(line.starts_with(kept));
        }
    }
}
