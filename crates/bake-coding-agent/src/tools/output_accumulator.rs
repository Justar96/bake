//! Pi's `src/core/tools/output-accumulator.ts` (v1.12.0
//! `145f6b3a1f9239e82e587ad60a17290227ae1b55`; see the crate's `NOTICE`):
//! a decoded display tail and a raw output file once either display limit
//! is exceeded.
//!
//! I/O is synchronous and backpressures the caller; there are no background
//! writes. [`OutputAccumulator::finish`] flushes the decoder and closes the
//! file. Spill-file creation, write, or flush failures (Pi 1.6.1 #10585) do
//! not poison the accumulator: any partial spill file is removed, the error
//! is recorded in [`OutputSnapshot::full_output_error`], and the in-memory
//! tail remains available. Spill files survive drop for subsequent tool
//! reads; their owner must remove the private directory when no longer needed.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use super::output_files;
use super::truncate::{TruncatedBy, TruncationOptions, TruncationResult, truncate_tail};
use super::utf8::{Decoder, decode_all};

#[derive(Debug, Clone)]
pub struct OutputAccumulatorOptions {
    pub limits: TruncationOptions,
    /// Existing, trusted parent directory. Defaults to the OS temporary directory.
    /// Unix spills use a new 0700 directory and 0600 file; Windows inherits ACLs.
    pub temp_directory: PathBuf,
    /// ASCII letters, digits, hyphens and underscores only. Defaults to
    /// `bake-output`, where Pi's is `pi-output`.
    pub temp_file_prefix: String,
}

impl Default for OutputAccumulatorOptions {
    fn default() -> Self {
        Self {
            limits: TruncationOptions::default(),
            temp_directory: std::env::temp_dir(),
            temp_file_prefix: "bake-output".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSnapshot {
    pub content: String,
    pub truncation: TruncationResult,
    pub full_output_path: Option<PathBuf>,
    /// Why the full output could not be saved to a spill file, when saving failed.
    pub full_output_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullOutput {
    pub content: String,
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Open,
    Finished,
}

/// Retains at most four times the display byte limit as decoded tail text
/// (or four bytes for a zero limit), plus at most the byte limit as raw data.
/// An individual append can temporarily allocate in proportion to its input.
#[derive(Debug)]
pub struct OutputAccumulator {
    options: OutputAccumulatorOptions,
    max_rolling_bytes: usize,
    decoder: Decoder,
    raw: Vec<u8>,
    tail: String,
    tail_starts_at_line_boundary: bool,
    total_raw_bytes: usize,
    total_decoded_bytes: usize,
    completed_lines: usize,
    total_lines: usize,
    current_line_bytes: usize,
    current_line_has_non_whitespace: bool,
    last_completed_line_bytes: usize,
    last_non_blank_line_bytes: usize,
    state: State,
    path: Option<PathBuf>,
    file: Option<File>,
    spill_error: Option<String>,
}

impl OutputAccumulator {
    /// Creates an empty accumulator without filesystem effects. Invalid prefixes
    /// return `InvalidInput`; zero limits are supported as Pi supports them.
    pub fn new(options: OutputAccumulatorOptions) -> io::Result<Self> {
        output_files::validate_prefix(&options.temp_file_prefix)?;
        Ok(Self {
            max_rolling_bytes: options.limits.max_bytes.saturating_mul(2).max(1),
            options,
            decoder: Decoder::default(),
            raw: Vec::new(),
            tail: String::new(),
            tail_starts_at_line_boundary: true,
            total_raw_bytes: 0,
            total_decoded_bytes: 0,
            completed_lines: 0,
            total_lines: 0,
            current_line_bytes: 0,
            current_line_has_non_whitespace: false,
            last_completed_line_bytes: 0,
            last_non_blank_line_bytes: 0,
            state: State::Open,
            path: None,
            file: None,
            spill_error: None,
        })
    }

    /// Appends one process-output chunk. Invalid UTF-8 becomes U+FFFD in
    /// snapshots; the spill file always preserves the original bytes.
    /// After finish, returns `InvalidInput` without writing. Spill-file I/O
    /// failures are recorded on the accumulator rather than returned as errors.
    pub fn append(&mut self, data: &[u8]) -> io::Result<()> {
        if self.state != State::Open {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cannot append to a finished output accumulator",
            ));
        }
        self.total_raw_bytes = self
            .total_raw_bytes
            .checked_add(data.len())
            .ok_or_else(counter_overflow)?;
        let text = self.decoder.decode(data);
        self.append_decoded(&text)?;
        if self.spill_error.is_some() {
            return Ok(());
        }
        if self.should_spill() {
            self.ensure_file();
        }
        if let Some(file) = &mut self.file {
            if let Err(error) = file.write_all(data) {
                self.fail_spill(error);
            }
        } else if self.spill_error.is_none() {
            self.raw.extend_from_slice(data);
        }
        Ok(())
    }

    /// Flushes an unfinished UTF-8 sequence, persists any newly truncated
    /// output, and closes the file. Repeated successful calls are harmless.
    /// Files are not fsynced; this is output retention, not a durable journal.
    /// Spill-file failures are recorded rather than failing `finish`.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.state == State::Finished {
            return Ok(());
        }
        let rest = self.decoder.finish();
        self.append_decoded(rest)?;
        if self.spill_error.is_none() && self.should_spill() {
            self.ensure_file();
        }
        if let Some(mut file) = self.file.take()
            && let Err(error) = file.flush()
        {
            drop(file);
            self.fail_spill(error);
        }
        self.state = State::Finished;
        Ok(())
    }

    /// A display snapshot without finalizing the decoder. Truncated output
    /// already has a spill file (or a recorded spill error); no separate
    /// persistence request is needed.
    pub fn snapshot(&self) -> io::Result<OutputSnapshot> {
        let mut truncation = truncate_tail(self.retained_text(), self.options.limits);
        truncation.truncated = self.total_lines > self.options.limits.max_lines
            || self.total_decoded_bytes > self.options.limits.max_bytes;
        truncation.truncated_by = if truncation.truncated {
            truncation.truncated_by.or(Some(
                if self.total_decoded_bytes > self.options.limits.max_bytes {
                    TruncatedBy::Bytes
                } else {
                    TruncatedBy::Lines
                },
            ))
        } else {
            None
        };
        truncation.total_lines = self.total_lines;
        truncation.total_bytes = self.total_decoded_bytes;
        Ok(OutputSnapshot {
            content: truncation.content.clone(),
            truncation,
            full_output_path: self.path.clone(),
            full_output_error: self.spill_error.clone(),
        })
    }

    /// Decoded UTF-8 bytes since the last newline, excluding pending bytes.
    pub fn last_line_bytes(&self) -> usize {
        self.current_line_bytes
    }

    /// Decoded UTF-8 bytes of the overlong line shown when `last_line_partial`
    /// is set: the current open line if non-blank (or itself over the byte
    /// limit), otherwise the last non-blank completed line so a trailing
    /// newline or blank lines do not report `0B` (Pi 1.6.1 #12350).
    pub fn partial_line_bytes(&self) -> usize {
        if self.current_line_bytes > 0 {
            if self.current_line_has_non_whitespace
                || self.current_line_bytes > self.options.limits.max_bytes
            {
                self.current_line_bytes
            } else if self.last_non_blank_line_bytes > 0 {
                self.last_non_blank_line_bytes
            } else {
                self.current_line_bytes
            }
        } else if self.last_non_blank_line_bytes > 0
            && self.last_completed_line_bytes <= self.options.limits.max_bytes
        {
            self.last_non_blank_line_bytes
        } else {
            self.last_completed_line_bytes
        }
    }

    /// Read after [`Self::finish`]. A spilled file exceeding `max_bytes`
    /// keeps its first and last halves around Pi's byte-omission marker.
    /// When spilling failed, falls back to the retained in-memory tail
    /// (Pi 1.6.1 #10585). As in Pi, output still held in memory ignores this
    /// read limit. The marker is additional to it; incomplete boundary
    /// characters are omitted.
    pub fn read_full_output(&self, max_bytes: usize) -> io::Result<FullOutput> {
        if self.state != State::Finished {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Finish the output accumulator before reading full output",
            ));
        }
        if self.spill_error.is_some() {
            return Ok(self.read_retained_output(max_bytes));
        }
        let Some(path) = &self.path else {
            return Ok(FullOutput {
                content: decode_all(&self.raw),
                truncated: false,
            });
        };
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        if size <= max_bytes as u64 {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            return Ok(FullOutput {
                content: decode_all(&bytes),
                truncated: false,
            });
        }
        let head_bytes = max_bytes / 2;
        let tail_bytes = max_bytes - head_bytes;
        let mut head = vec![0; head_bytes];
        let mut tail = vec![0; tail_bytes];
        file.read_exact(&mut head)?;
        file.seek(SeekFrom::Start(size - tail_bytes as u64))?;
        file.read_exact(&mut tail)?;
        let head_text = Decoder::default().decode(&head);
        let tail_start = tail
            .iter()
            .position(|byte| byte & 0xc0 != 0x80)
            .unwrap_or(tail.len());
        let tail_text = decode_all(&tail[tail_start..]);
        let omitted = size - max_bytes as u64;
        Ok(FullOutput {
            content: format!("{head_text}\n\n[... {omitted} bytes omitted ...]\n\n{tail_text}"),
            truncated: true,
        })
    }

    /// The retained tail, for display and as the fallback of
    /// [`Self::read_full_output`]. Clipping drops the partial first line of the
    /// tail. When the tail is only the end of one over-long line (plus blank
    /// lines), nothing non-blank is left, so it keeps the end of that line
    /// instead (Pi 1.6.0 #12062).
    fn retained_text(&self) -> &str {
        let clipped = if self.tail_starts_at_line_boundary {
            self.tail.as_str()
        } else {
            self.tail
                .find('\n')
                .map_or(self.tail.as_str(), |index| &self.tail[index + 1..])
        };
        if clipped.trim().is_empty() {
            self.tail.as_str()
        } else {
            clipped
        }
    }

    /// The retained tail within `max_bytes`, marked as truncated only when
    /// output is missing (Pi's `readRetainedOutput`).
    fn read_retained_output(&self, max_bytes: usize) -> FullOutput {
        let retained = self.retained_text();
        let bytes = retained.as_bytes();
        let slice = if bytes.len() > max_bytes {
            let mut start = bytes.len() - max_bytes;
            while start < bytes.len() && !retained.is_char_boundary(start) {
                start += 1;
            }
            &retained[start..]
        } else {
            retained
        };
        let omitted = self.total_decoded_bytes.saturating_sub(slice.len());
        if omitted == 0 {
            FullOutput {
                content: slice.to_owned(),
                truncated: false,
            }
        } else {
            FullOutput {
                content: format!("[... {omitted} bytes omitted ...]\n\n{slice}"),
                truncated: true,
            }
        }
    }

    fn append_decoded(&mut self, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.total_decoded_bytes = self
            .total_decoded_bytes
            .checked_add(text.len())
            .ok_or_else(counter_overflow)?;
        self.tail.push_str(text);
        if self.tail.len() > self.max_rolling_bytes.saturating_mul(2) {
            let mut start = self.tail.len() - self.max_rolling_bytes;
            while !self.tail.is_char_boundary(start) {
                start += 1;
            }
            self.tail_starts_at_line_boundary = self.tail.as_bytes()[start - 1] == b'\n';
            // Reallocate only the retained suffix; a huge chunk must not leave
            // its allocation resident for the rest of the process lifetime.
            self.tail = self.tail[start..].to_owned();
        }
        if let Some(first_newline) = text.find('\n') {
            let mut newlines = 0usize;
            let first = &text[..first_newline];
            let completed_len = self
                .current_line_bytes
                .checked_add(first.len())
                .ok_or_else(counter_overflow)?;
            let completed_non_blank =
                self.current_line_has_non_whitespace || first.chars().any(|c| !c.is_whitespace());
            self.last_completed_line_bytes = completed_len;
            if completed_non_blank {
                self.last_non_blank_line_bytes = completed_len;
            }
            newlines += 1;

            let mut rest = &text[first_newline + 1..];
            while let Some(next_newline) = rest.find('\n') {
                let seg = &rest[..next_newline];
                self.last_completed_line_bytes = seg.len();
                if seg.chars().any(|c| !c.is_whitespace()) {
                    self.last_non_blank_line_bytes = seg.len();
                }
                newlines += 1;
                rest = &rest[next_newline + 1..];
            }
            self.completed_lines = self
                .completed_lines
                .checked_add(newlines)
                .ok_or_else(counter_overflow)?;
            self.current_line_bytes = rest.len();
            self.current_line_has_non_whitespace = rest.chars().any(|c| !c.is_whitespace());
        } else {
            self.current_line_bytes = self
                .current_line_bytes
                .checked_add(text.len())
                .ok_or_else(counter_overflow)?;
            if !self.current_line_has_non_whitespace {
                self.current_line_has_non_whitespace = text.chars().any(|c| !c.is_whitespace());
            }
        }
        self.total_lines = self
            .completed_lines
            .checked_add(usize::from(self.current_line_bytes > 0))
            .ok_or_else(counter_overflow)?;
        Ok(())
    }

    fn should_spill(&self) -> bool {
        self.total_raw_bytes > self.options.limits.max_bytes
            || self.total_decoded_bytes > self.options.limits.max_bytes
            || self.total_lines > self.options.limits.max_lines
    }

    fn ensure_file(&mut self) {
        if self.path.is_some() || self.spill_error.is_some() {
            return;
        }
        let (path, mut file) = match output_files::create(
            &self.options.temp_directory,
            &self.options.temp_file_prefix,
        ) {
            Ok(created) => created,
            Err(error) => {
                self.raw = Vec::new();
                self.spill_error = Some(error.to_string());
                return;
            }
        };
        if let Err(error) = file.write_all(&self.raw) {
            drop(file);
            remove_spill_file(&path);
            self.raw = Vec::new();
            self.spill_error = Some(error.to_string());
            return;
        }
        self.raw = Vec::new();
        self.path = Some(path);
        self.file = Some(file);
    }

    fn fail_spill(&mut self, error: io::Error) {
        self.file = None;
        if let Some(path) = self.path.take() {
            remove_spill_file(&path);
        }
        self.raw = Vec::new();
        if self.spill_error.is_none() {
            self.spill_error = Some(error.to_string());
        }
    }
}

fn remove_spill_file(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
}

fn counter_overflow() -> io::Error {
    io::Error::other("Output byte or line count exceeds the platform limit")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_chunks_release_their_allocation_after_trimming() {
        let mut accumulator = OutputAccumulator::new(OutputAccumulatorOptions {
            limits: TruncationOptions {
                max_lines: 2000,
                max_bytes: 1024,
            },
            ..Default::default()
        })
        .unwrap();
        // This pure stage owns tail allocation; no file or global temp path is used.
        accumulator
            .append_decoded(&"x".repeat(8 * 1024 * 1024))
            .unwrap();
        assert_eq!(accumulator.tail.len(), 2048);
        assert_eq!(accumulator.tail.capacity(), 2048);
        assert_eq!(accumulator.snapshot().unwrap().content, "x".repeat(1024));
    }

    #[test]
    fn overlong_line_followed_by_trailing_newline_or_blank_lines_retains_tail_and_size() {
        let mut accumulator = OutputAccumulator::new(OutputAccumulatorOptions {
            limits: TruncationOptions {
                max_lines: 2000,
                max_bytes: 100,
            },
            temp_directory: PathBuf::from("/nonexistent-bake-spill-dir-for-test"),
            ..Default::default()
        })
        .unwrap();
        let line = format!("{}TAIL", "x".repeat(500));
        accumulator
            .append(format!("{line}\n\n").as_bytes())
            .unwrap();
        accumulator.finish().unwrap();
        let snapshot = accumulator.snapshot().unwrap();
        assert!(snapshot.truncation.truncated);
        assert!(snapshot.truncation.last_line_partial);
        assert!(snapshot.content.ends_with("TAIL\n"));
        assert_eq!(accumulator.partial_line_bytes(), 504);
        assert!(snapshot.full_output_path.is_none());
        assert!(snapshot.full_output_error.is_some());
    }

    #[test]
    fn spill_creation_failure_keeps_in_memory_tail_and_records_error() {
        let mut accumulator = OutputAccumulator::new(OutputAccumulatorOptions {
            limits: TruncationOptions {
                max_lines: 2000,
                max_bytes: 64,
            },
            temp_directory: PathBuf::from("/nonexistent-bake-spill-dir-for-test"),
            ..Default::default()
        })
        .unwrap();
        let payload = format!("{}FINAL\n", "a\n".repeat(100));
        accumulator.append(payload.as_bytes()).unwrap();
        accumulator.finish().unwrap();
        let snapshot = accumulator.snapshot().unwrap();
        assert!(snapshot.truncation.truncated);
        assert!(snapshot.content.ends_with("FINAL"));
        assert!(snapshot.full_output_path.is_none());
        assert!(snapshot.full_output_error.is_some());
        let full = accumulator.read_full_output(1024).unwrap();
        assert!(full.content.contains("FINAL"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn disk_write_failure_keeps_in_memory_tail_and_records_error() {
        let mut accumulator = OutputAccumulator::new(OutputAccumulatorOptions::default()).unwrap();
        // The kernel's failing device exercises a real write error, including
        // the error after a spill has already opened successfully.
        accumulator.file = Some(File::options().write(true).open("/dev/full").unwrap());
        accumulator.append(b"cannot write\n").unwrap();
        assert!(accumulator.file.is_none());
        assert!(accumulator.path.is_none());
        assert!(accumulator.spill_error.is_some());
        accumulator.finish().unwrap();
        let snapshot = accumulator.snapshot().unwrap();
        assert_eq!(snapshot.content, "cannot write\n");
        assert!(snapshot.full_output_error.is_some());
        let full = accumulator.read_full_output(1024).unwrap();
        assert_eq!(full.content, "cannot write\n");
        assert!(!full.truncated);
    }
}
