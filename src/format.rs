//! Indents JSON and XML for reading. Works on the start of a file, or a broken one: nothing is
//! checked, and only the white space between parts changes.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Json,
    Xml,
}

/// Deeper levels stay at this indent, or a hostile file would be mostly spaces.
const MAX_INDENT: usize = 64;

/// By the file's name, or how the text starts if the name says nothing (many logs hold JSON).
pub fn kind(name: &str, text: &str) -> Option<Kind> {
    let name = name.to_lowercase();
    let name = name.strip_suffix(".gz").unwrap_or(&name);
    match name.rsplit('/').next()?.rsplit_once('.').map_or("", |(_, ext)| ext) {
        "json" | "jsonl" | "ndjson" | "geojson" => return Some(Kind::Json),
        "xml" | "xsd" | "xsl" | "xslt" | "svg" | "rss" | "kml" | "gpx" => return Some(Kind::Xml),
        _ => {}
    }
    let start = text.trim_start_matches('\u{feff}').trim_start();
    if start.starts_with("<?xml") {
        return Some(Kind::Xml);
    }
    let inside = start.strip_prefix('{')?.trim_start();
    inside.starts_with(['"', '}']).then_some(Kind::Json)
}

/// Stops soon after `limit` bytes; then the second value is true.
pub fn format(kind: Kind, text: &str, limit: usize) -> (String, bool) {
    match kind {
        Kind::Json => json(text, limit),
        Kind::Xml => xml(text, limit),
    }
}

fn new_line(out: &mut String, depth: usize) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.extend(std::iter::repeat_n("  ", depth.min(MAX_INDENT)));
}

fn json(text: &str, limit: usize) -> (String, bool) {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut rest = text;
    let mut spaced = false;
    while let Some(c) = rest.chars().next() {
        if out.len() >= limit {
            return (out, true);
        }
        let len = match c {
            '"' => string_end(rest),
            '{' | '[' | '}' | ']' | ',' | ':' => 1,
            c if c.is_whitespace() => {
                spaced = true;
                rest = &rest[c.len_utf8()..];
                continue;
            }
            _ => rest.find(|c: char| c.is_whitespace() || "\"{}[],:".contains(c)).unwrap_or(rest.len()),
        };
        let (token, after) = rest.split_at(len);
        rest = after;
        // Values side by side: one per line at the top (JSON lines), kept apart in broken JSON.
        if spaced && !matches!(c, '}' | ']' | ',' | ':') && !out.is_empty() && !out.ends_with([' ', '\n']) {
            out.push(if depth == 0 { '\n' } else { ' ' });
        }
        spaced = false;
        match c {
            '{' | '[' => {
                out.push(c);
                let inside = rest.trim_start();
                if inside.starts_with(if c == '{' { '}' } else { ']' }) {
                    out.push_str(&inside[..1]);
                    rest = &inside[1..];
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                new_line(&mut out, depth);
            }
            ':' => out.push_str(": "),
            _ => out.push_str(token),
        }
    }
    (out, false)
}

/// Length of the string `s` starts with, quotes included, or all of `s` if it never ends.
fn string_end(s: &str) -> usize {
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate().skip(1) {
        match b {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => return i + 1,
            _ => {}
        }
    }
    s.len()
}

fn xml(text: &str, limit: usize) -> (String, bool) {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut rest = text;
    // Right after an opening tag, or after the text following one: `<a>text</a>` stays on a line.
    let mut inline = false;
    let mut opened = false;
    while !rest.is_empty() {
        if out.len() >= limit {
            return (out, true);
        }
        let cdata = rest.starts_with("<![CDATA[");
        if cdata || !rest.starts_with('<') {
            let len = if cdata { through(rest, "]]>") } else { rest.find('<').unwrap_or(rest.len()) };
            let (mut part, after) = rest.split_at(len);
            rest = after;
            let whole = opened && rest.starts_with("</");
            if !cdata && (!whole || part.trim().is_empty() && part.contains('\n')) {
                part = part.trim();
            }
            if part.is_empty() {
                continue;
            }
            if !opened {
                new_line(&mut out, depth);
            }
            out.push_str(part);
            inline = opened;
            opened = false;
            continue;
        }
        let (tag, after) = rest.split_at(tag_end(rest));
        rest = after;
        let closing = tag.starts_with("</");
        if closing {
            depth = depth.saturating_sub(1);
        }
        if !(closing && inline) {
            new_line(&mut out, depth);
        }
        out.push_str(tag);
        opened = !closing && !tag.starts_with("<!") && !tag.starts_with("<?") && !tag.ends_with("/>");
        inline = opened;
        depth += usize::from(opened);
    }
    (out, false)
}

fn through(s: &str, end: &str) -> usize {
    s.find(end).map_or(s.len(), |i| i + end.len())
}

fn tag_end(s: &str) -> usize {
    if s.starts_with("<!--") {
        return through(s, "-->");
    }
    if s.starts_with("<?") {
        return through(s, "?>");
    }
    // A `>` may sit in a quoted attribute, or in the [...] of a DOCTYPE.
    let (mut quote, mut brackets) = (None, 0usize);
    for (i, b) in s.bytes().enumerate() {
        match (quote, b) {
            (Some(q), _) if q == b => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'[') => brackets += 1,
            (None, b']') => brackets = brackets.saturating_sub(1),
            (None, b'>') if brackets == 0 => return i + 1,
            _ => {}
        }
    }
    s.len()
}
