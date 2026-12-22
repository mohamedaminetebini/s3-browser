#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! A fast S3 browser: `state` holds what is open, `work` talks to S3, `ui` draws it.
mod content;
mod format;
mod remember;
mod rows;
mod state;
mod ui;
mod work;

use rune::AppSpec;
use state::State;

/// `--snap out.png --scene files` in a debug build draws a real public folder.
#[cfg(debug_assertions)]
const SCENES: &[(&str, fn(&mut State))] = &[
    ("files", |s| open_public(s, "", Some("readme.txt"))),
    ("grid", |s| {
        s.grid = true;
        open_public(s, "", Some("ghcnd-inventory.txt"));
    }),
    ("download", |s| {
        open_public(s, "", None);
        s.grid = true;
        let to = std::env::temp_dir().join("s3-browser-scene");
        std::fs::create_dir_all(&to).expect("can't create a folder");
        let f = s.folder_mut().expect("a folder is open");
        f.picked.extend(["readme.txt", "mingle-list.txt", "ghcnd-stations.txt"].map(String::from));
        s.download_to(s3_speed::download::To::Folder(to));
        while s.downloading() {
            s.receive();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }),
    ("format", |s| {
        s.formatted = true;
        open_public(s, "", Some("index.html"));
        // The public bucket has no JSON: lay out a sample in its place.
        let v = s.session.as_mut().and_then(|s| s.viewer.as_mut()).expect("a file is open");
        v.key = "logs/sample.json".into();
        let sample = br#"{"time":"2026-12-22T21:04:11Z","level":"error","request":{"id":"a1","path":"/orders","retries":[1,2,3],"tags":[]},"ok":false}"#;
        v.text = content::text(&v.key, sample, true, true);
    }),
    ("gzip", |s| open_public(s, "csv.gz/", Some("csv.gz/1763.csv.gz"))),
];
#[cfg(not(debug_assertions))]
const SCENES: &[(&str, fn(&mut State))] = &[];

#[cfg(debug_assertions)]
fn open_public(s: &mut State, prefix: &str, file: Option<&str>) {
    s.login.bucket = rune::TextEdit::new("noaa-ghcn-pds");
    s.login.public = true;
    s.sign_in();
    let wait = |s: &mut State| while s.login.busy || s.folder().is_some_and(|f| f.loading) || s.viewer().is_some_and(|v| v.loading) {
        s.receive();
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    wait(s);
    s.open(prefix);
    wait(s);
    if let (Some(file), Some(f)) = (file, s.folder_mut()) {
        f.table.select(file);
        f.picked.insert(file.into());
        s.select(file);
        wait(s);
    }
}

fn spec() -> AppSpec<State> {
    AppSpec {
        scenes: SCENES,
        min_size: Some((640.0, 420.0)),
        setup: Some(|s: &mut State, waker| {
            s.work.set_waker(waker);
            s.work.recall();
        }),
        poll: Some(|s: &mut State, _, tx| {
            let changed = s.receive();
            if changed {
                tx.instant();
            }
            changed
        }),
        ..AppSpec::new("Fast S3 Browser", (1100.0, 760.0), State::default, ui::view)
    }
}

/// Also the name of the Linux menu entry, so the window gets its icon.
const APP_ID: &str = "io.github.fast_s3_browser";

fn main() {
    // The setup program is this program with its files attached.
    #[cfg(windows)]
    rune_update::win_install::cli::run_if_asked_with_product(
        || Some(rune_update::win_install::product::ProductSpec::new("Fast S3 Browser", APP_ID, "s3-browser.exe", env!("CARGO_PKG_VERSION"))),
        work::cache_dir,
    );
    // This Rune version's drawing cache can miss changes in a list that wasn't there at first.
    // Drawing without it costs about 0.4 ms a frame.
    // SAFETY: no other thread has started yet.
    unsafe { std::env::set_var("RUNE_PAINT_KEEP", "0") };
    rune::set_app_id(APP_ID);
    // Only looks: worth starting without.
    _ = rune::set_app_icon(include_bytes!("../assets/logo.png").as_slice());
    rune::run(spec());
}

#[cfg(test)]
mod tests;
