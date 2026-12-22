use std::borrow::Cow;
use std::sync::atomic::Ordering::Relaxed;

use rune::{Align, Cx, El, GrowthSpec, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Cell, Checkbox, Field, Kit, Progress, ScrollBar, SegmentedControl, SplitPane, Table, TableColumn,
    TextInput, glyphs,
};

use crate::rows::{self, is_folder};
use crate::state::{Download, Folder, Session, State};

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = Kit::neutral(cx.system_dark());
    let page = col().w_full().h_full().fill(k.c.page);
    let Some(session) = &s.session else { return page.center().child(login(s, &k)) };
    let upper = SplitPane::horizontal(s.side, buckets(session, s.login.not_saved.as_deref(), &k), files(s, session, &k))
        .key("side-split").label("Resize the bucket list").min_sizes(140.0, 360.0)
        .on_change(|s: &mut State, r| s.side = r)
        .build(&k);
    page.child(
        SplitPane::vertical(s.upper, upper, contents(session, &k))
            .key("bottom-split").label("Resize the file contents").min_sizes(180.0, 90.0)
            .on_change(|s: &mut State, r| s.upper = r)
            .build(&k),
    )
}

fn note(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.text_small).color(k.c.text_muted)
}

fn problem(k: &Kit, s: &str) -> El {
    text(s.to_owned()).font(k.ty.text_small).color(k.c.danger.fg)
}

/// Panels whose contents change need a key each, or Rune takes one for the other.
fn panel(key: &'static str) -> El {
    col().key(key).w_full().h_full().min_w(0.0).min_h(0.0).padding(10.0).gap(8.0)
}

fn middle(key: &'static str, child: El) -> El {
    col().key(key).w_full().grow(1.0).min_h(0.0).padding(16.0).center().child(child)
}

fn login(s: &State, k: &Kit) -> El {
    let l = &s.login;
    let field = |key: &'static str, label: &'static str, hint: &'static str, edit: &TextEdit, get: fn(&mut State) -> &mut TextEdit| {
        Field::new()
            .label(label)
            .control(
                TextInput::new(edit).label(label).placeholder(hint).width(None).large()
                    .on_edit(get)
                    .on_submit(|s: &mut State, _| s.sign_in())
                    .build(k)
                    .key(key),
            )
            .build(k)
            .w_full()
    };
    let mut form = col().key("login").w(380.0).gap(14.0)
        .child(text("Connect to S3").font(k.ty.ui_medium).color(k.c.text_base));
    if !l.public {
        form = form
            .child(field("key-id", "Access key ID", "Empty: use ~/.aws", &l.key_id, |s| &mut s.login.key_id))
            .child(field("secret", "Secret access key", "", &l.secret, |s| &mut s.login.secret));
    }
    let hint = if l.public { "Name of the public bucket" } else { "Empty: show all buckets" };
    form = form
        .child(field("bucket", if l.public { "Bucket" } else { "Bucket (optional)" }, hint, &l.bucket, |s| &mut s.login.bucket))
        .child(
            row().w_full().gap(12.0)
                .child(field("region", "Region", "Automatic on AWS", &l.region, |s| &mut s.login.region).grow(1.0).flex_basis(0.0))
                .child(field("endpoint", "Endpoint", "Only if not AWS", &l.endpoint, |s| &mut s.login.endpoint).grow(1.0).flex_basis(0.0)),
        )
        .child(Checkbox::new(l.public).label("Public bucket, no keys needed").on_toggle(|s: &mut State| s.login.public = !s.login.public).build(k).key("public"))
        .child(Checkbox::new(l.remember).label("Remember on this computer").on_toggle(|s: &mut State| s.toggle_remember()).build(k).key("remember"));
    if let Some(e) = &l.error {
        form = form.child(problem(k, e).key("login-error").w_full());
    }
    if let Some(e) = &l.not_saved {
        form = form.child(problem(k, e).key("not-saved").w_full());
    }
    form.child(
        Button::new(if l.busy { "Connecting…" } else { "Connect" })
            .variant(ButtonVariant::Contrast)
            .disabled(l.busy)
            .on_press(|s: &mut State| s.sign_in())
            .build(k)
            .key("connect"),
    )
    .child(note(k, if l.remember { if cfg!(windows) { "Kept encrypted in Windows Credential Manager." } else { "Kept encrypted in your system's keyring." } } else { "Your keys are gone when you close the app." }))
}

/// Left: every bucket.
fn buckets(s: &Session, not_saved: Option<&str>, k: &Kit) -> El {
    let shown: Vec<String> = s.shown_buckets().cloned().collect();
    let list = if shown.is_empty() {
        middle("no-buckets", note(k, if s.buckets.is_empty() { "This account has no buckets." } else { "No buckets match." }))
    } else {
        let (current, kit) = (s.bucket.clone(), k.clone());
        let (names, keys) = (shown.clone(), shown);
        col().key("bucket-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().key("bucket-list").w_full().growth(GrowthSpec::default()).virtual_rows(
                    names.len(),
                    30.0,
                    move |_: &State, i| Cow::Owned(format!("bucket:{}", keys[i])),
                    move |_: &State, i| {
                        let name = names[i].clone();
                        let chosen = current.as_ref() == Some(&name);
                        row().w_full().h(30.0).px(8.0).center_y().radius(kit.radius.sm)
                            .fill(if chosen { kit.selection() } else { rune::Color::TRANSPARENT })
                            .hover_fill(if chosen { kit.selection() } else { kit.c.hover })
                            .role("button").label(name.clone()).focusable(true)
                            .child(text(name.clone()).font(kit.ty.ui).color(kit.c.text_base).truncate().min_w(0.0))
                            .on_press(move |s: &mut State| s.open_bucket(&name))
                    },
                ),
            )
            .scroll_bar(k)
    };
    panel("buckets")
        .child(
            TextInput::new(&s.bucket_filter).label("Filter buckets").placeholder("Filter buckets").width(None)
                .on_edit(|s: &mut State| &mut s.session.as_mut().expect("shown only when signed in").bucket_filter)
                .build(k)
                .key("bucket-filter"),
        )
        .child(list)
        .children(not_saved.map(|e| problem(k, e).key("not-saved").w_full()))
        .child(
            row().w_full().center_y()
                .child(note(k, format!("{} bucket{}", rows::count(s.buckets.len()), if s.buckets.len() == 1 { "" } else { "s" })).grow(1.0))
                .child(Button::new("Sign out").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.sign_out()).build(k).key("sign-out")),
        )
}

/// Right: the open folder.
fn files(s: &State, session: &Session, k: &Kit) -> El {
    let Some(f) = &session.folder else {
        return panel("no-folder").child(middle("choose-bucket", match (&session.bucket_error, &session.bucket) {
            (Some(e), _) => problem(k, e).key("bucket-error"),
            (_, Some(b)) => note(k, format!("Opening {b}…")),
            _ => note(k, "Choose a bucket on the left."),
        }));
    };
    let ghost = |label: &str, on: bool| Button::new(label).variant(ButtonVariant::Ghost).disabled(!on);
    let bar = row().key("file-bar").w_full().gap(6.0).center_y()
        .child(ghost("Up", !f.target.prefix.is_empty()).on_press(|s: &mut State| s.up()).build(k).key("up"))
        .child(ghost("Refresh", true).on_press(|s: &mut State| s.refresh()).build(k).key("refresh"))
        .child(crumbs(f, k).grow(1.0).flex_basis(0.0).min_w(0.0))
        .child(
            TextInput::new(&f.filter).label("Filter files").placeholder("Filter files").width(Some(150.0))
                .on_edit(|s: &mut State| &mut s.folder_mut().expect("shown only with a folder").filter)
                .on_change(|s: &mut State, _| if let Some(f) = s.folder_mut() { f.filtered() })
                .build(k)
                .key("filter"),
        )
        .child(
            SegmentedControl::new(&["List", "Grid"], Some(usize::from(s.grid)))
                .key("layout").label("Layout").segment_key(0, "as-list").segment_key(1, "as-grid").fit()
                .on_pick(|s: &mut State, i, _: &mut Tx| s.show_as(i == 1))
                .build(k),
        );
    let body = if f.shown.is_empty() {
        middle("no-files", note(k, match () {
            _ if f.loading => "Loading…",
            _ if f.error.is_some() => "Couldn't load this folder.",
            _ if f.entries.is_empty() => "This folder is empty.",
            _ => "No names match the filter.",
        }))
    } else if s.grid {
        grid(f, k)
    } else {
        table(s, k).grow(1.0).min_h(0.0)
    };
    let files = panel("files")
        .child(bar)
        .child(col().key("frame").w_full().grow(1.0).min_h(0.0).radius(k.radius.md).fill(k.c.bg_base).clip_rounded(k.radius.md).child(body))
        .child(status(s, f, k));
    match &s.download {
        Some(d) => files.child(download(d, k)),
        None => files,
    }
}

fn crumbs(f: &Folder, k: &Kit) -> El {
    let crumb = |label: String, prefix: String| {
        let key = format!("crumb:{prefix}");
        Button::new(label).variant(ButtonVariant::Ghost).on_press(move |s: &mut State| s.open(&prefix)).build(k).key(key)
    };
    let mut end = 0;
    let parts = f.target.prefix.split_inclusive('/').map(|part| {
        end += part.len();
        crumb(format!("/ {}", part.trim_end_matches('/')), f.target.prefix[..end].to_owned())
    });
    row().key("crumbs").center_y().clip_x().child(crumb(f.target.bucket.clone(), String::new())).children(parts)
}

fn entry(s: &State, i: usize) -> Option<(&Folder, &s3_speed::Entry)> {
    let f = s.folder()?;
    Some((f, f.entries.get(*f.shown.get(i)? as usize)?))
}

fn entry_key(s: &State, i: usize) -> Cow<'_, str> {
    entry(s, i).map_or(Cow::Borrowed(""), |(_, e)| Cow::Borrowed(e.key.as_str()))
}

fn open_if_folder(s: &mut State, key: &str) {
    if key.ends_with('/') {
        s.open(key);
    }
}

fn table(s: &State, k: &Kit) -> El {
    Table::new_opt(
        |s: &State| s.folder().map(|f| &f.table),
        |s: &mut State| s.folder_mut().map(|f| &mut f.table),
        |s: &State| s.folder().map_or(0, |f| f.shown.len()),
        entry_key,
    )
    .name("Files")
    .column(TableColumn::new("name", "Name").flex(1.0).min(140.0).sortable())
    .column(TableColumn::new("size", "Size").width(90.0).min(70.0).max(180.0).align(Align::End).sortable())
    .column(TableColumn::new("modified", "Modified (UTC)").width(150.0).min(120.0).max(240.0).sortable())
    .cell(|s: &State, i, column| {
        let Some((f, e)) = entry(s, i) else { return Cell::text("") };
        match column {
            "name" => Cell::text(&e.key[f.target.prefix.len()..]),
            _ if is_folder(e) => Cell::text(if column == "size" { "Folder" } else { "" }).muted(),
            "size" => Cell::text(rows::size(e.size)),
            _ => Cell::text(rows::date(e.modified)).muted(),
        }
    })
    .on_sort(|s: &mut State, _, _, _| if let Some(f) = s.folder_mut() { f.arrange() })
    .on_select(|s: &mut State, key, _| s.select(key))
    .on_open(|s: &mut State, key, _| open_if_folder(s, key))
    .scroll_bar(true)
    .build(s, k)
}

fn grid(f: &Folder, k: &Kit) -> El {
    const TILE: (f32, f32) = (132.0, 104.0);
    let kit = k.clone();
    col().key(format!("grid:{}", f.target.prefix)).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false })
        .child(col().key("tiles").w_full().padding(8.0).gap(8.0).virtual_grid(f.shown.len(), TILE, entry_key, move |s: &State, i| {
            let k = &kit;
            let Some((f, e)) = entry(s, i) else { return el() };
            let (folder, chosen) = (is_folder(e), f.picked.contains(&e.key));
            let name = e.key[f.target.prefix.len()..].trim_end_matches('/');
            let (pressed, opened) = (e.key.clone(), e.key.clone());
            col().size(TILE.0, TILE.1).padding(8.0).gap(6.0).center().radius(k.radius.md)
                .fill(if chosen { k.selection() } else { rune::Color::TRANSPARENT })
                .hover_fill(if chosen { k.selection() } else { k.c.hover })
                .role("button").label(name.to_owned()).focusable(true)
                .child(icon(if folder { &glyphs::FOLDER } else { &glyphs::FILE_TEXT }, 30.0).color(if folder { k.c.icon_accent } else { k.c.icon_muted }))
                .child(text(name.to_owned()).font(k.ty.text_small).color(k.c.text_base).truncate().max_w(TILE.0 - 16.0))
                .child(note(k, if folder { "Folder".into() } else { rows::size(e.size) }))
                .on_press(move |s: &mut State, tx: &mut Tx| s.pick(&pressed, tx.mods()))
                .on_double_press(move |s: &mut State| open_if_folder(s, &opened))
        }))
        .scroll_bar(k)
}

/// How the download is going, or how it went.
fn download(d: &Download, k: &Kit) -> El {
    let line = row().key("download-line").w_full().gap(10.0).center_y();
    let words = |s: String| note(k, s).key("download-status").grow(1.0).flex_basis(0.0).min_w(0.0).truncate();
    let end = |label: &str| Button::new(label).on_press(|s: &mut State| s.end_download()).build(k).key("download-end");
    let files = |n: usize| format!("{} file{}", rows::count(n), if n == 1 { "" } else { "s" });
    let Some(result) = &d.result else {
        let p = &d.progress;
        let (all, bytes) = (p.files.load(Relaxed), p.bytes.load(Relaxed));
        let (done, bytes_done) = (p.files_done.load(Relaxed), p.bytes_done.load(Relaxed));
        if all == 0 {
            return line.child(words("Finding the files…".into())).child(end("Cancel"));
        }
        let share = if bytes == 0 { done as f32 / all as f32 } else { (bytes_done as f64 / bytes as f64).min(1.0) as f32 };
        let text = format!("Saved {} of {}  ·  {} of {}", rows::count(done as usize), files(all as usize), rows::size(bytes_done), rows::size(bytes));
        return line
            .child(words(text))
            .child(el().w(160.0).child(Progress::new(Some(share)).label("Download").build(k)))
            .child(end("Cancel"));
    };
    let line = match result {
        Err(e) => line.child(problem(k, &format!("Download failed: {e}")).key("download-error").grow(1.0).flex_basis(0.0).min_w(0.0)),
        Ok(r) if r.missing > 0 => line.child(
            problem(k, &format!("Saved {}, {} couldn't be saved. {}", files(r.saved), rows::count(r.missing), r.first_error.as_deref().unwrap_or_default()))
                .key("download-error").grow(1.0).flex_basis(0.0).min_w(0.0),
        ),
        Ok(r) if r.saved == 0 => line.child(words("There were no files in there.".into())),
        Ok(r) => line.child(words(format!("Saved {} to {}", files(r.saved), d.folder.display()))),
    };
    let folder = d.folder.clone();
    let line = if matches!(result, Ok(r) if r.saved > 0) {
        line.child(
            Button::new("Open folder")
                .on_press(move |_: &mut State| _ = std::process::Command::new(if cfg!(windows) { "explorer.exe" } else { "xdg-open" }).arg(&folder).spawn())
                .build(k)
                .key("open-folder"),
        )
    } else {
        line
    };
    line.child(end("Close"))
}

fn status(s: &State, f: &Folder, k: &Kit) -> El {
    let seconds = |d: std::time::Duration| format!("{:.2} s", d.as_secs_f64());
    let total = rows::count(f.entries.len());
    let mut parts = vec![if f.shown.len() == f.entries.len() || f.filter.text.trim().is_empty() {
        format!("{total} items")
    } else {
        format!("{} of {total} items", rows::count(f.shown.len()))
    }];
    if let Some(first) = f.first {
        parts.push(format!("first rows in {}", seconds(first)));
    }
    if let Some((time, stats)) = &f.finished {
        parts.push(format!("complete in {} with {} request{}", seconds(*time), stats.requests, if stats.requests == 1 { "" } else { "s" }));
        if stats.capped {
            parts.push("stopped early: this folder is too big to list in full".into());
        }
    } else if f.loading {
        parts.push(if f.from_disk { "saved copy, checking for changes…".into() } else { "loading…".into() });
    }
    let mut line = row().key("status-line").w_full().gap(8.0).center_y()
        .child(note(k, parts.join("  ·  ")).key("status").grow(1.0).flex_basis(0.0).min_w(0.0).truncate());
    if let Some(e) = &f.error {
        line = line.child(problem(k, e).key("folder-error"));
    }
    let selected = f.selected_len(s.grid);
    line.child(note(k, f.region.clone()).key("region")).child(
        Button::new(if selected > 1 { format!("Download {}", rows::count(selected)) } else { "Download".into() })
            .disabled(selected == 0 || s.downloading())
            .on_press(|s: &mut State, tx: &mut Tx| s.ask_download(tx))
            .build(k)
            .key("download"),
    )
}

/// Bottom: the file that was clicked.
fn contents(s: &Session, k: &Kit) -> El {
    let Some(v) = &s.viewer else { return panel("no-viewer").child(middle("choose-file", note(k, "Click a file to see its contents here."))) };
    let partial = v.read() < v.total;
    let cut = v.text.as_ref().is_some_and(|t| t.cut);
    let amount = match (v.loading, partial) {
        (true, _) => "Loading…".into(),
        _ if cut => format!("{} · too long to show in full", rows::size(v.total)),
        (_, true) => format!("First {} of {}", rows::size(v.read()), rows::size(v.total)),
        _ => rows::size(v.total),
    };
    let mut bar = row().key("viewer-bar").w_full().gap(10.0).center_y()
        .child(text(v.key.clone()).key("viewer-name").font(k.ty.ui_medium).color(k.c.text_base).truncate().grow(1.0).flex_basis(0.0).min_w(0.0))
        .child(note(k, amount).key("viewer-size"));
    let formatted = v.text.as_ref().is_some_and(|t| t.formatted);
    if v.error.is_none() && v.text.as_ref().is_some_and(|t| t.kind.is_some()) {
        bar = bar.child(
            Button::new(if formatted { "Show original" } else { "Format" })
                .disabled(v.loading)
                .on_press(|s: &mut State| s.toggle_format())
                .build(k)
                .key("format"),
        );
    }
    if partial && !cut && !v.loading && v.error.is_none() && v.text.is_some() {
        bar = bar.child(Button::new("Load more").on_press(|s: &mut State| s.read_more()).build(k).key("load-more"));
    }
    let body = match v.text.as_ref().map(|t| &t.lines) {
        _ if v.error.is_some() => middle("viewer-failed", problem(k, v.error.as_deref().unwrap_or_default()).key("viewer-error")),
        None => middle("not-text", note(k, "This file isn't text, so it can't be shown here.")),
        Some(lines) if lines.is_empty() => middle("no-text", note(k, if v.loading { "Loading…" } else { "This file is empty." })),
        Some(lines) => {
            let (font, color) = (k.ty.mono, k.c.text_base);
            col().key(format!("text:{formatted}:{}", v.key)).w_full().grow(1.0).min_h(0.0).px(10.0).scroll(ScrollSpec { stick_bottom: false })
                .child(col().key("lines").w_full().selection_group(true).growth(GrowthSpec::default()).virtual_rows(
                    lines.len(),
                    18.0,
                    |_: &State, i| Cow::Owned(format!("line-{i}")),
                    move |s: &State, i| {
                        let line = s.viewer().and_then(|v| v.text.as_ref()?.lines.get(i)).map_or("", String::as_str);
                        // A blank line still takes a line's height.
                        text(if line.is_empty() { " " } else { line }.to_owned()).font(font).color(color).w_full().selectable(true)
                    },
                ))
                .scroll_bar(k)
        }
    };
    panel("viewer")
        .child(bar)
        .child(col().key("viewer-frame").w_full().grow(1.0).min_h(0.0).radius(k.radius.md).fill(k.c.bg_base).clip_rounded(k.radius.md).child(body))
}
