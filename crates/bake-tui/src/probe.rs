//! What the terminal says about itself, asked once at startup, in raw mode,
//! before the input reader starts.
//!
//! One write asks every question, with device attributes (`CSI c`) last.
//! Every terminal answers that one, and terminals answer in order, so its
//! reply ends the wait; a question a terminal does not know is ignored, so
//! an older terminal behaves as if nothing was asked:
//!
//! - a one-pixel Kitty graphics query, which draws nothing, when images may
//!   be shown and the environment did not name a protocol
//!   ([`crate::graphics`]);
//! - `CSI 16 t`, a cell's size in pixels;
//! - `CSI > q` (XTVERSION), the terminal's name and version, which finds
//!   Ghostty where the environment does not, as over SSH with a fallback
//!   `TERM` ([`crate::indicators`]);
//! - `OSC 7501 ; ?`, the Program Status Protocol, revision 0.4
//!   (<https://www.superlogical.com/rex/docs/build/program-status>), which
//!   Rex answers ([`crate::indicators`]).
//!
//! Inside tmux or screen nothing is asked: they answer for themselves, not
//! for the terminal behind them. Bytes read that are not an answer are
//! dropped.

use crate::graphics::Protocol;
use crate::lifecycle::one_line;

/// The Kitty graphics query's id, which its answer repeats.
const GRAPHICS_ID: u32 = 31;
/// The most characters of the terminal's name kept.
const VERSION: usize = 64;
/// The most bytes read before the answers are taken as they are.
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_REPLY: usize = 4096;

/// What the terminal answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Answers {
    /// It answered the Kitty graphics query.
    pub(crate) kitty_graphics: bool,
    /// Its device attributes name Sixel.
    pub(crate) sixel: bool,
    /// A cell's width and height in pixels.
    pub(crate) cell: Option<(u16, u16)>,
    /// Its XTVERSION name and version, one line.
    pub(crate) version: Option<String>,
    /// It answered the Program Status Protocol's query.
    pub(crate) program_status: bool,
}

impl Answers {
    /// The image protocol it says it draws: Kitty graphics when it answered
    /// that query, else Sixel when its device attributes name it.
    pub(crate) fn graphics(&self) -> Option<Protocol> {
        if self.kitty_graphics {
            Some(Protocol::Kitty)
        } else if self.sixel {
            Some(Protocol::Sixel)
        } else {
            None
        }
    }

    /// Whether its XTVERSION names Ghostty.
    pub(crate) fn ghostty(&self) -> bool {
        self.version
            .as_deref()
            .is_some_and(|version| version.to_ascii_lowercase().starts_with("ghostty"))
    }
}

/// Whether the terminal may be asked: not inside tmux or screen.
pub(crate) fn may_ask(env: impl Fn(&str) -> Option<String>) -> bool {
    !multiplexed(&env)
}

/// Whether tmux or screen stands between Bake and the terminal.
pub(crate) fn multiplexed(env: &impl Fn(&str) -> Option<String>) -> bool {
    env("TMUX").is_some() || env("STY").is_some()
}

/// The questions written, the graphics query only when `graphics`.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn questions(graphics: bool) -> String {
    let mut asked = String::new();
    if graphics {
        asked.push_str(&format!(
            "\x1b_Gi={GRAPHICS_ID},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"
        ));
    }
    asked.push_str("\x1b[16t\x1b[>q\x1b]7501;?\x1b\\\x1b[c");
    asked
}

/// Asks the terminal ([`questions`]) and waits up to `wait` for the
/// device attributes that end its answers.
#[cfg(unix)]
pub(crate) fn ask(graphics: bool, wait: std::time::Duration) -> Answers {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let mut out = std::io::stdout();
    if out
        .write_all(questions(graphics).as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        return Answers::default();
    }
    let fd = std::io::stdin().as_raw_fd();
    let deadline = std::time::Instant::now() + wait;
    let mut reply = Vec::new();
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = i32::try_from(left.as_millis()).unwrap_or(i32::MAX).max(1);
        // SAFETY: `poll` is one valid pollfd for the call's duration.
        let ready = unsafe { libc::poll(&raw mut poll, 1, millis) };
        if ready <= 0 {
            break;
        }
        let mut buffer = [0u8; 256];
        // SAFETY: `buffer` is valid for writes of its length.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        let Ok(read) = usize::try_from(read) else {
            break;
        };
        if read == 0 {
            break;
        }
        reply.extend_from_slice(&buffer[..read]);
        if attributes(&reply).is_some() || reply.len() > MAX_REPLY {
            break;
        }
    }
    parse(&reply)
}

/// What the answers in `bytes` say.
pub(crate) fn parse(bytes: &[u8]) -> Answers {
    let text = String::from_utf8_lossy(bytes);
    Answers {
        kitty_graphics: text.contains(&format!("\x1b_Gi={GRAPHICS_ID};OK")),
        sixel: attributes(bytes).is_some_and(|list| list.split(';').skip(1).any(|n| n == "4")),
        cell: cell(&text),
        version: version(&text),
        program_status: text.contains("\x1b]7501;?"),
    }
}

/// The parameters of the device attributes answer, `CSI ? ... c`.
fn attributes(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("\x1b[?") {
        rest = &rest[start + 3..];
        let end = rest
            .find(|ch: char| !(ch.is_ascii_digit() || ch == ';'))
            .unwrap_or(rest.len());
        if rest[end..].starts_with('c') {
            return Some(rest[..end].to_owned());
        }
    }
    None
}

/// The cell size in `CSI 6 ; height ; width t`.
fn cell(text: &str) -> Option<(u16, u16)> {
    let start = text.find("\x1b[6;")?;
    let rest = &text[start + 4..];
    let end = rest.find('t')?;
    let (height, width) = rest[..end].split_once(';')?;
    let (height, width) = (height.parse::<u16>().ok()?, width.parse::<u16>().ok()?);
    (height > 0 && width > 0).then_some((width, height))
}

/// The XTVERSION answer, `DCS > | text ST`, as one line; `None` unless
/// it is complete and says something.
fn version(text: &str) -> Option<String> {
    let start = text.find("\x1bP>|")?;
    let rest = &text[start + 4..];
    let end = rest.find(['\x1b', '\x07'])?;
    Some(one_line(&rest[..end], VERSION)).filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn every_question_goes_before_the_device_attributes_that_end_the_wait() {
        let asked = questions(true);
        assert!(asked.starts_with("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"));
        assert!(asked.ends_with("\x1b[16t\x1b[>q\x1b]7501;?\x1b\\\x1b[c"));
        assert_eq!(questions(false), "\x1b[16t\x1b[>q\x1b]7501;?\x1b\\\x1b[c");
    }

    #[test]
    fn ghostty_answers_graphics_cell_and_name() {
        let answers =
            parse(b"\x1b_Gi=31;OK\x1b\\\x1b[6;36;17t\x1bP>|ghostty 1.3.1\x1b\\\x1b[?62;22;52c");
        assert_eq!(
            answers,
            Answers {
                kitty_graphics: true,
                sixel: false,
                cell: Some((17, 36)),
                version: Some("ghostty 1.3.1".into()),
                program_status: false,
            }
        );
        assert_eq!(answers.graphics(), Some(Protocol::Kitty));
        assert!(answers.ghostty());
    }

    #[test]
    fn rex_answers_the_program_status_query() {
        // The answer revision 0.4 of the protocol gives as its example.
        let answers = parse(
            b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\\x1b[?62;22c",
        );
        assert!(answers.program_status);
        // BEL ends it as well as ST.
        assert!(parse(b"\x1b]7501;?\x07\x1b[?1;2c").program_status);
    }

    #[test]
    fn an_older_terminal_answers_only_its_device_attributes() {
        let answers = parse(b"\x1b[?1;2c");
        assert_eq!(answers, Answers::default());
        assert_eq!(answers.graphics(), None);
        assert!(!answers.ghostty());
        // Sixel named in the attributes, with a cell size.
        let sixel = parse(b"\x1b[6;20;10t\x1b[?61;4;6;7;14;21;22;23;24;28;32;42c");
        assert_eq!(sixel.graphics(), Some(Protocol::Sixel));
        assert_eq!(sixel.cell, Some((10, 20)));
        assert_eq!(
            parse(b"\x1b_Gi=31;ENOTSUPPORTED\x1b\\\x1b[?64;1;2c").graphics(),
            None
        );
        assert_eq!(parse(b"\x1b[?4;1c").graphics(), None);
    }

    #[test]
    fn incomplete_or_hostile_answers_say_nothing() {
        assert_eq!(parse(b"\x1b[?1;2"), Answers::default());
        assert_eq!(parse(b"\xff\x1b[?"), Answers::default());
        assert_eq!(parse(b"\x1b[6;0;9t").cell, None);
        assert_eq!(parse(b"\x1b[6;19").cell, None);
        assert_eq!(parse(b"\x1b[4;400;800t").cell, None);
        assert_eq!(parse(b"a\x1b[6;19;9tb").cell, Some((9, 19)));
        // An unended name, or an empty one, is no name.
        assert_eq!(parse(b"\x1bP>|ghostty").version, None);
        assert_eq!(parse(b"\x1bP>|  \x1b\\").version, None);
        // A name is one bounded line.
        let long = format!("\x1bP>|{}\x07", "x\u{9b}".repeat(100));
        let version = parse(long.as_bytes()).version.unwrap();
        assert!(version.chars().count() <= VERSION);
        assert!(!version.chars().any(char::is_control));
    }

    #[test]
    fn nothing_is_asked_through_tmux_or_screen() {
        assert!(may_ask(env(&[("TERM", "xterm-256color")])));
        assert!(!may_ask(env(&[("TMUX", "/tmp/t")])));
        assert!(!may_ask(env(&[("STY", "1.pts")])));
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(512))]
        #[test]
        fn any_bytes_parse_to_bounded_clean_answers(
            bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512),
        ) {
            let answers = parse(&bytes);
            if let Some(version) = &answers.version {
                proptest::prop_assert!(version.chars().count() <= VERSION);
                proptest::prop_assert!(!version.chars().any(char::is_control));
            }
            if let Some((width, height)) = answers.cell {
                proptest::prop_assert!(width > 0 && height > 0);
            }
        }

        #[test]
        fn answers_survive_noise_around_them(
            before in "[a-z0-9 ]{0,40}",
            name in "[A-Za-z][A-Za-z0-9 .()-]{0,40}",
        ) {
            let reply = format!("{before}\x1bP>|{name}\x1b\\\x1b]7501;?\x1b\\\x1b[?62c");
            let answers = parse(reply.as_bytes());
            proptest::prop_assert!(answers.program_status);
            proptest::prop_assert_eq!(answers.version, Some(one_line(&name, VERSION)).filter(|n| !n.is_empty()));
        }
    }
}
