use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use flate2::{Compression, write::GzEncoder};
use rune::{App, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, TextEdit};
use rune_kit::SortDir;
use s3_speed::Entry;

use crate::{content, format::{self, Kind}, remember, rows, spec, state::State};

fn e(key: &str, size: u64, modified: i64) -> Entry {
    Entry { key: key.into(), size, modified }
}

#[test]
fn folders_come_first_and_the_filter_ignores_case() {
    let entries = [e("a/", 0, 0), e("a/Big.txt", 9, 1), e("a/small.TXT", 1, 3), e("a/z/", 0, 0), e("a/b/", 0, 0)];
    let names = |filter, column, dir| -> Vec<&str> {
        rows::arrange(&entries, "a/", filter, column, dir).iter().map(|i| &entries[*i as usize].key[2..]).collect()
    };
    assert_eq!(names("", "name", SortDir::Ascending), ["b/", "z/", "Big.txt", "small.TXT"]);
    assert_eq!(names("", "size", SortDir::Ascending), ["b/", "z/", "small.TXT", "Big.txt"]);
    assert_eq!(names(" txt", "modified", SortDir::Descending), ["small.TXT", "Big.txt"]);
}

#[test]
fn sizes_dates_and_counts_read_well() {
    assert_eq!([0, 1023, 1024, 1_048_575, 5_368_709_120].map(rows::size), ["0 B", "1023 B", "1.0 KB", "1.0 MB", "5.0 GB"]);
    assert_eq!([0, 951_782_400, 1_709_164_799, 1_798_675_440, -1].map(rows::date),
        ["1970-01-01 00:00", "2000-02-29 00:00", "2024-02-28 23:59", "2026-12-31 00:04", "1969-12-31 23:59"]);
    assert_eq!([7, 999, 1000, 1_234_567].map(rows::count), ["7", "999", "1,000", "1,234,567"]);
}

#[test]
fn text_is_split_into_lines_and_anything_else_is_refused() {
    let lines = |b: &[u8], complete| content::text("a.txt", b, complete, false).unwrap().lines;
    assert_eq!(lines(b"a\r\n\n\tb\n", true), ["a", "", "    b"]);
    assert!(lines(b"", true).is_empty());
    assert!(content::text("a.txt", b"PNG\0\x01", true, false).is_none());
    // "é" cut in half by the end of the download, and genuinely broken text.
    assert_eq!(lines(b"caf\xc3", false), ["caf"]);
    assert_eq!(lines(b"caf\xc3", true), ["caf\u{fffd}"]);
    let long = lines("é".repeat(3000).as_bytes(), true);
    assert_eq!((long.len(), long.concat().chars().count()), (3, 3000));
}

#[test]
fn gzip_is_unpacked_even_when_cut_short_or_huge() {
    let pack = |text: &[u8]| {
        let mut z = GzEncoder::new(vec![], Compression::default());
        z.write_all(text).unwrap();
        z.finish().unwrap()
    };
    assert_eq!(content::text("a.txt", &pack(b"one\ntwo\n"), true, false).unwrap().lines, ["one", "two"]);
    let log: String = (0..50_000).map(|i| format!("{i} {}\n", i * 7919 % 10_007)).collect();
    let packed = pack(log.as_bytes());
    let start = content::text("a.txt", &packed[..packed.len() / 2], false, false).unwrap().lines;
    assert!(start.len() > 1000 && log.starts_with(&start[..1000].join("\n")));
    let bomb = pack(&vec![b'\n'; 100 << 20]);
    assert!(bomb.len() < 200_000);
    let start = content::text("a.txt", &bomb, true, false).unwrap();
    assert_eq!((start.lines.len(), start.cut), (1_000_000, true));
}

fn formatted(kind: Kind, text: &str) -> String {
    let (out, cut) = format::format(kind, text, 1 << 20);
    assert!(!cut);
    out
}

#[test]
fn json_is_indented_without_changing_values() {
    let j = |text: &str| formatted(Kind::Json, text);
    let nice = "{\n  \"b\": 1.50,\n  \"a\": [\n    \"x, {y}: \\\" z\",\n    {}\n  ],\n  \"n\": 12345678901234567890\n}";
    assert_eq!(j(r#"{"b":1.50,"a":["x, {y}: \" z",{ }],"n":12345678901234567890}"#), nice);
    assert_eq!(j(nice), nice, "already formatted");
    assert_eq!(j("{\"a\":1}\r\n\r\n{\"a\":2}\n"), "{\n  \"a\": 1\n}\n{\n  \"a\": 2\n}");
    // Cut short, and broken: nothing goes missing.
    assert_eq!(j(r#"[1,{"é":"unfin"#), "[\n  1,\n  {\n    \"é\": \"unfin");
    assert_eq!(j("}] a b [c d"), "\n}\n]\na\nb\n[\n  c d".trim_start());
}

#[test]
fn xml_is_indented_and_text_stays_with_its_tag() {
    let x = |text: &str| formatted(Kind::Xml, text);
    let nice = "<?xml version=\"1.0\"?>\n<!DOCTYPE a [<!ENTITY b \"c\">]>\n<a t=\"1 > 0\">\n  <!-- <b> -->\n  <b> x &amp; y </b>\n  <c/>\n  <d></d>\n  <e><![CDATA[<f>]]></e>\n</a>";
    let tight = nice.replace("\n  ", "").replace('\n', "");
    assert_eq!(x(&tight), nice);
    assert_eq!(x(nice), nice, "already formatted");
    assert_eq!(x("<p>one <b>two</b> three</p>"), "<p>one\n  <b>two</b>\n  three\n</p>");
    assert_eq!(x("<a><b>unfin"), "<a>\n  <b>unfin");
    assert_eq!(x("<a><b x=\"unfin"), "<a>\n  <b x=\"unfin");
}

#[test]
fn formatting_is_offered_by_name_or_content_and_stays_small() {
    assert_eq!(format::kind("a/B.JSON.gz", ""), Some(Kind::Json));
    assert_eq!(format::kind("a.xml", ""), Some(Kind::Xml));
    assert_eq!(format::kind("app.log", " {\"a\":1}"), Some(Kind::Json));
    assert_eq!(format::kind("feed", "\u{feff}<?xml version"), Some(Kind::Xml));
    assert_eq!(format::kind("app.log", "[2026-12-22] started"), None);
    assert_eq!(format::kind("a.json/readme.txt", "hi"), None);
    for (kind, part) in [(Kind::Json, "["), (Kind::Json, "[1,"), (Kind::Xml, "<a>")] {
        let (out, cut) = format::format(kind, &part.repeat(1_000_000), 1 << 20);
        assert!(cut && out.len() < (1 << 20) + 1000);
    }
}

const LOG_SIZE: usize = 300_000;

fn log() -> String {
    (0..).map(|i| format!("line {i:06}\n")).take(LOG_SIZE / 12).collect()
}

/// An account with two buckets, answering only signed requests. The key "one-bucket" may open
/// "logs" but not list the buckets.
fn fake_s3() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || for stream in server.incoming() {
        let mut stream = stream.unwrap();
        std::thread::spawn(move || {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while let Some(Ok(request)) = lines.next() {
                let headers: Vec<String> = lines.by_ref().map_while(Result::ok).take_while(|l| !l.is_empty()).map(|l| l.to_lowercase()).collect();
                let signed_by = |id: &str| headers.iter().any(|h| h.starts_with(&format!("authorization: aws4-hmac-sha256 credential={id}/")));
                let path = request.split(' ').nth(1).unwrap();
                let (path, query) = path.split_once('?').unwrap_or((path, ""));
                let file = |key: &str, size: usize| format!("<Contents><Key>{key}</Key><LastModified>2026-01-02T03:04:05.000Z</LastModified><Size>{size}</Size></Contents>");
                let list = |inside: String| format!("<ListBucketResult>{inside}</ListBucketResult>");
                let mut extra = String::new();
                let (code, body) = match path {
                    _ if !signed_by("test-id") && !(signed_by("one-bucket") && path.starts_with("/logs")) =>
                        ("403 Forbidden", "<Error><Code>AccessDenied</Code><Message>No entry</Message></Error>".into()),
                    "/" => ("200 OK", "<ListAllMyBucketsResult><Buckets><Bucket><Name>photos</Name></Bucket><Bucket><Name>mixed</Name></Bucket><Bucket><Name>logs</Name></Bucket></Buckets></ListAllMyBucketsResult>".into()),
                    "/logs/app/big.log" => {
                        let Some(range) = headers.iter().find_map(|h| h.strip_prefix("range: bytes=")) else {
                            // The whole file: the connection breaks a third of the way in.
                            let log = log();
                            _ = write!(stream, "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {LOG_SIZE}\r\n\r\n{}", &log[..LOG_SIZE / 3]);
                            _ = stream.shutdown(std::net::Shutdown::Both);
                            break;
                        };
                        let (from, to) = range.split_once('-').unwrap();
                        let (from, to) = (from.parse::<usize>().unwrap(), to.parse().unwrap_or(LOG_SIZE - 1).min(LOG_SIZE - 1));
                        extra = format!("Content-Range: bytes {from}-{to}/{LOG_SIZE}\r\n");
                        ("206 Partial Content", log()[from..=to].to_owned())
                    }
                    "/logs/app/empty.log" => ("200 OK", String::new()),
                    "/mixed" | "/mixed/" if query.contains("prefix=d%2F") => ("200 OK", list(["d/", "d/a", "d/a/b", "d/x:1.log", "d/x_1.log", "d/../up.log"].map(|k| file(k, 2)).concat())),
                    "/mixed" | "/mixed/" => ("200 OK", list(file("slow.log", 1000) + "<CommonPrefixes><Prefix>d/</Prefix></CommonPrefixes>")),
                    "/mixed/slow.log" => {
                        _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nstart");
                        std::thread::sleep(Duration::from_secs(3));
                        break;
                    }
                    _ if path.starts_with("/mixed/d/") => ("200 OK", "ok".into()),
                    "/logs/event.json" => {
                        extra = "Content-Range: bytes 0-8/9\r\n".into();
                        ("206 Partial Content", r#"{"a":[1]}"#.into())
                    }
                    "/logs" | "/logs/" if query.contains("prefix=app%2F") => ("200 OK", list(file("app/big.log", LOG_SIZE) + &file("app/empty.log", 0))),
                    "/logs" | "/logs/" => ("200 OK", list(file("event.json", 9) + &file("readme.md", 2048) + "<CommonPrefixes><Prefix>app/</Prefix></CommonPrefixes>")),
                    "/photos" | "/photos/" => ("200 OK", list(String::new())),
                    _ => ("404 Not Found", "<Error><Code>NoSuchKey</Code><Message>No such file</Message></Error>".into()),
                };
                if write!(stream, "HTTP/1.1 {code}\r\n{extra}Content-Length: {}\r\n\r\n{body}", body.len()).is_err() { break }
            }
        });
    });
    url
}

struct Window(Runtime<State>);

impl Window {
    fn new(test: &str) -> Self {
        let mut w = Window(App::new(spec()).headless_runtime((1100.0, 760.0), Env { system_dark: true, scale: 1.0 }));
        w.0.state.work.saved = Some(std::env::temp_dir().join(format!("s3-browser-test-{}-{test}", std::process::id())));
        w.0.state.work.store = rune::credentials::Credentials::memory();
        w.frames();
        w
    }
    fn frames(&mut self) {
        for _ in 0..30 { self.0.frame(1.0 / 60.0); }
    }
    fn press(&mut self, key: &str, times: usize) {
        let (x, y) = self.0.find(key).unwrap_or_else(|| panic!("no {key} on screen"));
        for _ in 0..times {
            self.0.pointer_down(x, y);
            self.0.pointer_up(x, y);
            self.0.frame(1.0 / 60.0);
        }
        self.frames();
    }
    fn click(&mut self, key: &str) { self.press(key, 1) }
    fn click_with(&mut self, key: &str, mods: Mods) {
        self.0.physical_input(PhysicalInput::Modifiers(mods));
        self.click(key);
        self.0.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    }
    /// Presses Download and answers the dialog.
    fn download_to(&mut self, path: PathBuf) {
        self.click("download");
        assert!(self.0.file_dialog().is_some(), "asks where to save");
        self.0.resolve_file_dialog(Some(path)).unwrap();
        self.frames();
    }
    fn downloaded(&mut self) -> &s3_speed::download::Report {
        self.wait("download", |s| !s.downloading());
        self.0.state.download.as_ref().unwrap().result.as_ref().unwrap().as_ref().unwrap()
    }
    fn temp(&self) -> PathBuf {
        let dir = self.0.state.work.saved.clone().unwrap().join("downloads");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn double_click(&mut self, key: &str) { self.press(key, 2) }
    fn type_text(&mut self, text: &str) {
        self.0.key(KeyEvent::from(Key::Text(text.into())));
        self.frames();
    }
    fn wait(&mut self, what: &str, done: impl Fn(&State) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done(&self.0.state) {
            assert!(Instant::now() < until, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
            self.0.state.receive();
        }
        self.0.invalidate();
        self.frames();
    }
    fn sign_in(&mut self, id: &str, bucket: &str) {
        let l = &mut self.0.state.login;
        l.key_id = TextEdit::new(id);
        l.secret = TextEdit::new("test-secret").secure();
        l.bucket = TextEdit::new(bucket);
        l.endpoint = TextEdit::new(fake_s3());
        self.0.invalidate();
        self.frames();
        self.click("connect");
        self.wait("sign in", |s| !s.login.busy);
    }
    fn names(&self) -> Vec<&str> {
        let f = self.0.state.folder().unwrap();
        f.shown.iter().map(|i| f.entries[*i as usize].key.as_str()).collect()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(dir) = &self.0.state.work.saved {
            _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn loaded(s: &State) -> bool {
    s.folder().is_some_and(|f| !f.loading)
}

fn viewed(s: &State) -> bool {
    s.viewer().is_some_and(|v| !v.loading)
}

#[test]
fn keys_alone_show_every_bucket_and_files_open_below() {
    let mut w = Window::new("all");
    w.sign_in("test-id", "");
    let session = w.0.state.session.as_ref().unwrap();
    assert_eq!((session.buckets.as_slice(), session.bucket.as_ref()), (["logs".to_owned(), "mixed".to_owned(), "photos".to_owned()].as_slice(), None));
    assert!(w.0.state.login.secret.text.is_empty(), "the form forgets the secret");

    w.click("bucket:photos");
    w.wait("photos", loaded);
    assert!(w.names().is_empty());
    w.click("bucket:logs");
    w.wait("logs", loaded);
    assert_eq!(w.names(), ["app/", "event.json", "readme.md"]);

    w.double_click("app/");
    w.wait("app", loaded);
    assert_eq!(w.names(), ["app/big.log", "app/empty.log"]);

    w.click("app/big.log");
    w.wait("start of the log", viewed);
    assert!(w.0.find("format").is_none(), "plain text has nothing to format");
    let v = w.0.state.viewer().unwrap();
    assert_eq!((v.read(), v.total), (256 << 10, LOG_SIZE as u64));
    assert_eq!(v.text.as_ref().unwrap().lines[1], "line 000001");
    assert!(w.0.find("line-3").is_some(), "lines are on screen");
    w.click("load-more");
    w.wait("rest of the log", viewed);
    let v = w.0.state.viewer().unwrap();
    assert_eq!(v.read(), LOG_SIZE as u64);
    assert!(v.text.as_ref().unwrap().lines.iter().map(String::as_str).eq(log().lines()), "both parts join up");
    assert!(w.0.find("load-more").is_none());

    // The arrow keys move on to the next file.
    w.click("app/big.log");
    w.0.key(KeyEvent::from(Key::Down));
    w.frames();
    assert_eq!(w.0.state.viewer().unwrap().key, "app/empty.log");

    w.click("filter");
    w.type_text("BIG");
    assert_eq!(w.names(), ["app/big.log"]);
    w.click("up");
    w.wait("back at the root", loaded);
    assert_eq!(w.names(), ["app/", "event.json", "readme.md"]);
    // Gone since it was listed.
    w.click("readme.md");
    w.wait("missing file", viewed);
    assert_eq!(w.0.state.viewer().unwrap().error.as_deref(), Some("No such file (NoSuchKey)"));

    w.click("sign-out");
    assert!(w.0.state.session.is_none() && w.0.find("connect").is_some());
}

#[test]
fn the_last_sign_in_is_remembered_until_told_otherwise() {
    let mut w = Window::new("remember");
    let store = w.0.state.work.store.clone();
    let saved = |store: &_| match remember::load(store) {
        remember::Remembered::On(s) => Some(s),
        _ => None,
    };
    w.sign_in("wrong", "logs");
    assert!(w.0.state.login.error.is_some());
    assert!(saved(&store).is_none(), "keys that don't work aren't saved");
    w.sign_in("test-id", "logs");
    w.wait("saving", |_| saved(&store).is_some());
    assert!(w.0.state.login.secret.text.is_empty());
    w.click("sign-out");
    w.wait("filled in after signing out", |s| s.login.secret.text == "test-secret");
    let endpoint = w.0.state.login.endpoint.text.clone();

    // A new start.
    let mut w = Window::new("remember-2");
    w.0.state.work.store = store.clone();
    w.0.state.work.recall();
    w.wait("filled in at the start", |s| s.login.secret.text == "test-secret");
    let l = &w.0.state.login;
    assert_eq!((l.key_id.text.as_str(), l.bucket.text.as_str(), &l.endpoint.text), ("test-id", "logs", &endpoint));
    w.click("connect");
    w.wait("signed in with it", loaded);
    w.click("sign-out");
    w.wait("back", |s| !s.login.secret.text.is_empty());
    w.click("remember");
    w.wait("wiped", |_| matches!(remember::load(&store), remember::Remembered::Off));
    w.click("connect");
    w.wait("signed in again", loaded);
    std::thread::sleep(Duration::from_millis(100));
    assert!(saved(&store).is_none(), "stays off");
}

/// Uses the real Credential Manager, under this app's own name: run by hand.
#[test]
#[ignore]
fn windows_keeps_it() {
    let store = rune::credentials::Credentials::system();
    assert!(matches!(remember::load(&store), remember::Remembered::Nothing), "something is saved already; not touching it");
    let s = remember::SignIn { key_id: "test".into(), secret: "made up".into(), ..Default::default() };
    remember::save(&store, Some(&s)).unwrap();
    let back = remember::load(&rune::credentials::Credentials::system());
    store.delete("s3-browser.last-sign-in").unwrap();
    assert!(matches!(back, remember::Remembered::On(b) if b == s));
    assert!(matches!(remember::load(&store), remember::Remembered::Nothing));
}

const CTRL: Mods = Mods { cmd: true, ctrl: true, ..Mods::NONE };
const SHIFT: Mods = Mods { shift: true, ..Mods::NONE };

/// Every file under `dir`, as `a/b`, sorted.
fn files_in(dir: &std::path::Path) -> Vec<String> {
    let mut found = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            found.extend(files_in(&path).into_iter().map(|f| format!("{name}/{f}")));
        } else {
            found.push(name);
        }
    }
    found.sort();
    found
}

#[test]
fn one_file_is_saved_under_the_chosen_name_even_if_the_connection_breaks() {
    let mut w = Window::new("save");
    w.sign_in("test-id", "logs");
    w.wait("logs", loaded);
    w.double_click("app/");
    w.wait("app", loaded);
    w.click("download");
    assert!(w.0.file_dialog().is_none(), "nothing is selected yet");
    w.click("app/big.log");
    w.click("download");
    assert_eq!(w.0.file_dialog().unwrap().1.file_name.as_deref(), Some("big.log"));
    w.0.resolve_file_dialog(None).unwrap();
    w.frames();
    assert!(w.0.state.download.is_none(), "closing the dialog downloads nothing");
    let dir = w.temp();
    std::fs::write(dir.join("mine.log"), "old").unwrap();
    w.download_to(dir.join("mine.log"));
    let r = w.downloaded();
    assert_eq!((r.saved, r.missing), (1, 0), "{r:?}");
    assert!(std::fs::read_to_string(dir.join("mine.log")).unwrap() == log());
    assert_eq!(files_in(&dir), ["mine.log"]);
    w.click("download-end");
    assert!(w.0.state.download.is_none());
}

#[test]
fn several_files_are_saved_without_replacing_any() {
    for grid in [false, true] {
        let mut w = Window::new(if grid { "many-grid" } else { "many-list" });
        w.sign_in("test-id", "logs");
        w.wait("logs", loaded);
        w.double_click("app/");
        w.wait("app", loaded);
        if grid {
            w.click("as-grid");
        }
        let selected = |w: &Window| w.0.state.folder().unwrap().selected_len(grid);
        w.click("app/big.log");
        w.click_with("app/empty.log", SHIFT);
        assert_eq!(selected(&w), 2);
        w.click_with("app/big.log", CTRL);
        assert_eq!(selected(&w), 1);
        w.click_with("app/big.log", CTRL);
        assert_eq!(selected(&w), 2);
        let dir = w.temp();
        std::fs::write(dir.join("empty.log"), "mine").unwrap();
        w.download_to(dir.clone());
        assert_eq!(w.downloaded().saved, 2);
        assert_eq!(files_in(&dir), ["big.log", "empty (2).log", "empty.log"]);
        assert_eq!(std::fs::read(dir.join("empty.log")).unwrap(), b"mine");
        w.click("filter");
        w.type_text("big");
        assert_eq!(selected(&w), 0, "hidden files don't stay selected");
    }
}

#[test]
fn folders_failures_and_cancelling() {
    let mut w = Window::new("folders");
    w.sign_in("test-id", "");
    w.click("bucket:mixed");
    w.wait("mixed", loaded);
    let dir = w.temp();
    w.click("d/");
    w.download_to(dir.clone());
    let r = w.downloaded();
    assert_eq!((r.saved, r.missing), (5, 0), "{r:?}");
    // A file and folder of one name, names Windows forbids, and a way out of the folder.
    assert_eq!(files_in(&dir), ["d/__/up.log", "d/a (2)", "d/a/b", "d/x_1 (2).log", "d/x_1.log"]);

    w.click("slow.log");
    w.download_to(dir.join("slow.log"));
    assert!(w.0.state.downloading());
    let part = dir.join("slow.log.s3part");
    w.wait("first bytes", |_| part.metadata().is_ok_and(|m| m.len() == 5));
    w.click("download-end");
    w.wait("clean-up", |_| !part.exists());
    assert!(!dir.join("slow.log").exists());

    w.click("bucket:logs");
    w.wait("logs", loaded);
    w.click("event.json");
    w.click_with("readme.md", CTRL);
    w.download_to(dir.clone());
    let r = w.downloaded();
    assert_eq!((r.saved, r.missing, r.first_error.as_deref()), (1, 1, Some("readme.md: No such file (NoSuchKey)")));
    assert!(!files_in(&dir).iter().any(|f| f.contains("s3part")));
}

#[test]
fn the_format_button_switches_back_and_forth() {
    let mut w = Window::new("format");
    w.sign_in("test-id", "logs");
    w.wait("logs", loaded);
    w.click("event.json");
    w.wait("the file", viewed);
    let lines = |w: &Window| w.0.state.viewer().unwrap().text.as_ref().unwrap().lines.clone();
    assert_eq!(lines(&w), [r#"{"a":[1]}"#]);
    w.click("format");
    w.wait("formatted", viewed);
    assert_eq!(lines(&w), ["{", "  \"a\": [", "    1", "  ]", "}"]);
    w.click("format");
    w.wait("original", viewed);
    assert_eq!(lines(&w), [r#"{"a":[1]}"#]);
}

#[test]
fn the_grid_opens_folders_and_files_too() {
    let mut w = Window::new("grid");
    w.sign_in("test-id", "logs");
    w.wait("logs", loaded);
    w.click("as-grid");
    assert!(w.0.state.grid);
    let side_by_side = |w: &Window, a: &str, b: &str| w.0.find(a).unwrap().1 == w.0.find(b).unwrap().1;
    assert!(side_by_side(&w, "app/", "readme.md"));
    w.double_click("app/");
    w.wait("app", loaded);
    w.click("app/big.log");
    w.wait("the log", viewed);
    assert_eq!(w.0.state.viewer().unwrap().text.as_ref().unwrap().lines[0], "line 000000");
    w.click("as-list");
    assert!(!side_by_side(&w, "app/big.log", "app/empty.log"));
}

#[test]
fn a_named_bucket_opens_directly_even_if_the_keys_cant_list_them() {
    let mut w = Window::new("one");
    w.click("public");
    w.click("connect");
    assert_eq!(w.0.state.login.error.as_deref(), Some("Enter the name of the public bucket."));
    w.click("public");
    w.sign_in("one-bucket", "");
    assert_eq!(w.0.state.login.error.as_deref(), Some("No entry (AccessDenied)"));
    w.sign_in("one-bucket", "logs");
    w.wait("logs", loaded);
    assert_eq!(w.0.state.session.as_ref().unwrap().buckets, ["logs"]);
    assert_eq!(w.names(), ["app/", "event.json", "readme.md"]);
}

#[test]
fn both_borders_can_be_dragged() {
    let mut w = Window::new("drag");
    w.sign_in("test-id", "logs");
    w.wait("logs", loaded);
    let (side, upper) = (w.0.state.side, w.0.state.upper);
    let mut drag = |x: f32, y: f32, dx: f32, dy: f32| {
        w.0.pointer_move(x, y);
        w.0.pointer_down(x, y);
        for i in 1..=10 {
            w.0.pointer_move(x + dx * i as f32 / 10.0, y + dy * i as f32 / 10.0);
            w.0.frame(1.0 / 60.0);
        }
        w.0.pointer_up(x + dx, y + dy);
        w.frames();
    };
    drag(1100.0 * side, 200.0, 110.0, 0.0);
    drag(600.0, 760.0 * upper, 0.0, -76.0);
    assert!((w.0.state.side - side - 0.1).abs() < 0.01, "{side} -> {}", w.0.state.side);
    assert!((w.0.state.upper - upper + 0.1).abs() < 0.01, "{upper} -> {}", w.0.state.upper);
}
