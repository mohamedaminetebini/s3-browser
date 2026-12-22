//! Turning the start of a file into lines to show.
use std::io::Read;

use flate2::read::MultiGzDecoder;

use crate::format::{self, Kind};

/// Unpacked text kept from one file, so a tiny archive can't fill the memory.
const MAX_UNPACKED: u64 = 64 << 20;
/// Longer lines are cut into pieces, or one line of a packed JSON file would be slow to lay out.
const MAX_LINE: usize = 2000;
const MAX_LINES: usize = 1_000_000;

#[derive(Default)]
pub struct Text {
    pub lines: Vec<String>,
    /// There was more than fits the limits above.
    pub cut: bool,
    /// Set if this can be formatted.
    pub kind: Option<Kind>,
    pub formatted: bool,
}

/// `formatted` asks for JSON and XML to be indented. `complete` is false when `bytes` is only the start of the file. `None` if this isn't text.
pub fn text(name: &str, bytes: &[u8], complete: bool, formatted: bool) -> Option<Text> {
    let mut unpacked = vec![];
    let mut complete = complete;
    let mut cut = false;
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        // Half an archive ends in an error; what came out before it is still good.
        let whole = MultiGzDecoder::new(bytes).take(MAX_UNPACKED).read_to_end(&mut unpacked).is_ok();
        cut = unpacked.len() as u64 == MAX_UNPACKED;
        complete &= whole && !cut;
        &unpacked
    } else {
        bytes
    };
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    let bytes = match std::str::from_utf8(bytes) {
        // The download stopped in the middle of a character.
        Err(e) if !complete && e.error_len().is_none() => &bytes[..e.valid_up_to()],
        _ => bytes,
    };
    let mut text = String::from_utf8_lossy(bytes);
    let kind = format::kind(name, &text);
    let formatted = formatted && kind.is_some();
    if formatted && let Some(kind) = kind {
        let (indented, stopped) = format::format(kind, &text, MAX_UNPACKED as usize);
        text = indented.into();
        cut |= stopped;
    }
    let mut lines = vec![];
    for line in text.lines() {
        if lines.len() >= MAX_LINES {
            cut = true;
            break;
        }
        let line = line.replace('\t', "    ");
        let mut rest = line.as_str();
        while rest.len() > MAX_LINE {
            let (head, tail) = rest.split_at(rest.floor_char_boundary(MAX_LINE));
            lines.push(head.to_owned());
            rest = tail;
        }
        lines.push(rest.to_owned());
    }
    Some(Text { lines, cut, kind, formatted })
}
