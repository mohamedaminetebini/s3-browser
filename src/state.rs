use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{FileDialogOptions, Mods, TextEdit, Tx};
use rune_kit::{SortDir, TableState};
use s3_speed::download::{Progress, Report, To, local_name};
use s3_speed::login::{Access, Account};
use s3_speed::{Entry, Stats, Target};

use crate::content::Text;
use crate::remember::{Remembered, SignIn};
use crate::rows;
use crate::work::{Kind, Message, Opened, Work};

/// Read when a file is clicked, and by each "Load more".
const FIRST_READ: u64 = 256 << 10;
const NEXT_READ: u64 = 1 << 20;

pub struct Login {
    pub bucket: TextEdit,
    pub key_id: TextEdit,
    pub secret: TextEdit,
    pub region: TextEdit,
    pub endpoint: TextEdit,
    pub public: bool,
    /// Keep this sign-in for the next start.
    pub remember: bool,
    pub busy: bool,
    pub error: Option<String>,
    /// Why the sign-in couldn't be saved.
    pub not_saved: Option<String>,
}

impl Login {
    fn sign_in(&self) -> SignIn {
        let text = |e: &TextEdit| e.text.trim().to_owned();
        SignIn {
            key_id: text(&self.key_id), secret: text(&self.secret), bucket: text(&self.bucket),
            region: text(&self.region), endpoint: text(&self.endpoint), public: self.public,
        }
    }

    fn fill(&mut self, s: SignIn) {
        self.key_id = TextEdit::new(s.key_id);
        self.secret = TextEdit::new(s.secret).secure();
        self.bucket = TextEdit::new(s.bucket);
        self.region = TextEdit::new(s.region);
        self.endpoint = TextEdit::new(s.endpoint);
        self.public = s.public;
    }
}

impl Default for Login {
    fn default() -> Self {
        let empty = || TextEdit::new("");
        Login {
            bucket: empty(), key_id: empty(), secret: empty().secure(), region: empty(), endpoint: empty(),
            public: false, remember: true, busy: false, error: None, not_saved: None,
        }
    }
}

/// Everything after signing in.
pub struct Session {
    account: Account,
    /// Which sign-in this is, for keeping saved listings apart. Never the secret.
    name: String,
    pub buckets: Vec<String>,
    pub bucket_filter: TextEdit,
    /// The bucket chosen on the left, maybe still opening.
    pub bucket: Option<String>,
    pub bucket_error: Option<String>,
    pub folder: Option<Folder>,
    pub viewer: Option<Viewer>,
}

impl Session {
    pub fn shown_buckets(&self) -> impl Iterator<Item = &String> {
        let filter = self.bucket_filter.text.trim().to_lowercase();
        self.buckets.iter().filter(move |b| b.to_lowercase().contains(&filter))
    }
}

pub struct Folder {
    pub target: Target,
    pub region: String,
    pub entries: Vec<Entry>,
    pub shown: Vec<u32>,
    pub table: TableState,
    /// The grid's selection, since only the table itself can change the table's.
    pub picked: HashSet<String>,
    /// Where a Shift-click in the grid starts from.
    picked_from: Option<String>,
    pub filter: TextEdit,
    started: Instant,
    pub first: Option<Duration>,
    pub from_disk: bool,
    pub loading: bool,
    pub finished: Option<(Duration, Stats)>,
    pub error: Option<String>,
}

impl Folder {
    fn new((target, region): Opened) -> Self {
        Folder {
            target, region,
            entries: vec![], shown: vec![], table: new_table(), picked: HashSet::new(), picked_from: None, filter: TextEdit::new(""),
            started: Instant::now(), first: None, from_disk: false, loading: false, finished: None, error: None,
        }
    }

    pub fn arrange(&mut self) {
        let (column, dir) = self.table.sort().unwrap_or(("name", SortDir::Ascending));
        self.shown = rows::arrange(&self.entries, &self.target.prefix, &self.filter.text, column, dir);
    }

    /// A new filter could hide selected files, and hidden files shouldn't be downloaded.
    pub fn filtered(&mut self) {
        self.clear_selection();
        self.arrange();
    }

    fn clear_selection(&mut self) {
        self.table.reset_selection();
        self.picked.clear();
        self.picked_from = None;
    }

    pub fn selected_len(&self, grid: bool) -> usize {
        if grid { self.picked.len() } else { self.table.selected_len() }
    }

    fn selected(&self, grid: bool) -> Vec<Entry> {
        let on = |key: &str| if grid { self.picked.contains(key) } else { self.table.is_selected(key) };
        self.entries.iter().filter(|e| on(&e.key)).cloned().collect()
    }

    /// A click in the grid: Ctrl adds or removes, Shift selects up to here.
    fn pick(&mut self, key: &str, mods: Mods) {
        let place = |key: &str| self.shown.iter().position(|i| self.entries[*i as usize].key == key);
        if mods.shift && let (Some(a), Some(b)) = (self.picked_from.as_deref().and_then(place), place(key)) {
            self.picked = self.shown[a.min(b)..=a.max(b)].iter().map(|i| self.entries[*i as usize].key.clone()).collect();
            return;
        }
        if !mods.cmd {
            self.picked.clear();
        }
        if !self.picked.remove(key) {
            self.picked.insert(key.to_owned());
        }
        self.picked_from = Some(key.to_owned());
    }

    fn got_rows(&mut self) {
        self.first.get_or_insert(self.started.elapsed());
        self.arrange();
    }

    fn receive(&mut self, message: Message, new_rows: &mut bool) {
        match message {
            Message::Saved(entries) => {
                self.entries = entries;
                self.from_disk = true;
                *new_rows = true;
            }
            Message::Page(mut page) => {
                // A refresh of a folder without a saved copy still shows the old rows.
                if self.first.is_none() && !*new_rows {
                    self.entries.clear();
                }
                self.entries.append(&mut page);
                *new_rows = true;
            }
            Message::Listed(Ok((entries, stats))) => {
                self.loading = false;
                self.from_disk = false;
                self.finished = Some((self.started.elapsed(), stats));
                *new_rows |= self.entries != entries || entries.is_empty();
                self.entries = entries;
            }
            Message::Listed(Err(e)) => {
                self.loading = false;
                self.error = Some(e);
            }
            _ => unreachable!("not about a folder"),
        }
    }
}

fn new_table() -> TableState {
    let mut table = TableState::new().multi_select(true);
    table.set_sort("name", SortDir::Ascending);
    table
}

/// The file shown in the bottom panel.
pub struct Viewer {
    target: Target,
    pub key: String,
    bytes: Arc<Vec<u8>>,
    pub total: u64,
    /// `None` if the file isn't text.
    pub text: Option<Text>,
    pub loading: bool,
    pub error: Option<String>,
}

impl Viewer {
    pub fn read(&self) -> u64 {
        self.bytes.len() as u64
    }
}

pub struct Download {
    pub progress: Arc<Progress>,
    /// Where the files go.
    pub folder: PathBuf,
    pub result: Option<Result<Report, String>>,
}

pub struct State {
    pub login: Login,
    pub session: Option<Session>,
    pub work: Work,
    pub download: Option<Download>,
    /// Offered again for the next download.
    last_folder: Option<PathBuf>,
    pub grid: bool,
    /// Show JSON and XML indented. Stays on for the next file.
    pub formatted: bool,
    /// The left panel's share of the width, and the upper half's share of the height.
    pub side: f32,
    pub upper: f32,
}

impl Default for State {
    fn default() -> Self {
        State { login: Login::default(), session: None, work: Work::default(), download: None, last_folder: None, grid: false, formatted: false, side: 0.22, upper: 0.62 }
    }
}

impl State {
    pub fn folder(&self) -> Option<&Folder> {
        self.session.as_ref()?.folder.as_ref()
    }

    pub fn folder_mut(&mut self) -> Option<&mut Folder> {
        self.session.as_mut()?.folder.as_mut()
    }

    pub fn viewer(&self) -> Option<&Viewer> {
        self.session.as_ref()?.viewer.as_ref()
    }

    pub fn sign_in(&mut self) {
        let l = &mut self.login;
        let text = |e: &TextEdit| Some(e.text.trim().to_owned()).filter(|t| !t.is_empty());
        let (id, secret, bucket) = (text(&l.key_id), text(&l.secret), text(&l.bucket));
        l.error = match (&bucket, &id, &secret) {
            (None, ..) if l.public => Some("Enter the name of the public bucket.".into()),
            (_, Some(_), None) | (_, None, Some(_)) if !l.public => Some("Enter both the access key ID and the secret.".into()),
            _ => None,
        };
        if l.error.is_some() {
            return;
        }
        let access = match (id, secret) {
            _ if l.public => Access::Public,
            (Some(id), Some(secret)) => Access::Keys { id, secret },
            _ => Access::Aws(None),
        };
        l.busy = true;
        self.work.sign_in(access, text(&l.region), text(&l.endpoint), bucket);
    }

    pub fn sign_out(&mut self) {
        self.work.cancel(Kind::Browse);
        self.work.cancel(Kind::View);
        self.work.cancel(Kind::Download);
        self.download = None;
        self.session = None;
        self.login.busy = false;
        // The form forgot the secret; get it back if it was saved.
        self.work.recall();
    }

    pub fn toggle_remember(&mut self) {
        self.login.remember = !self.login.remember;
        // Turning it on takes effect with the next sign-in that works.
        if !self.login.remember {
            self.work.remember(None);
        }
    }

    pub fn open_bucket(&mut self, bucket: &str) {
        let Some(s) = &mut self.session else { return };
        s.bucket = Some(bucket.to_owned());
        s.bucket_error = None;
        s.folder = None;
        s.viewer = None;
        self.work.cancel(Kind::View);
        self.work.open_bucket(s.account.clone(), bucket.to_owned());
    }

    fn opened(&mut self, opened: Opened) {
        self.work.warm_up(&opened.0);
        if let Some(s) = &mut self.session {
            s.folder = Some(Folder::new(opened));
            self.open("");
        }
    }

    pub fn open(&mut self, prefix: &str) {
        let Some(f) = self.folder_mut() else { return };
        f.target.prefix = prefix.to_owned();
        // The table's key changes with the folder, so scrolling starts at the top again.
        let (column, dir) = f.table.sort().map_or(("name".into(), SortDir::Ascending), |(c, d)| (c.to_owned(), d));
        f.table = new_table().key(format!("files:{prefix}"));
        f.table.set_sort(column, dir);
        f.filter = TextEdit::new("");
        f.clear_selection();
        f.entries.clear();
        f.shown.clear();
        f.from_disk = false;
        self.refresh();
    }

    pub fn refresh(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(f) = &mut s.folder else { return };
        f.started = Instant::now();
        f.first = None;
        f.finished = None;
        f.error = None;
        f.loading = true;
        self.work.list(f.target.clone(), &s.name);
    }

    pub fn up(&mut self) {
        let Some(f) = self.folder() else { return };
        let prefix = f.target.prefix.trim_end_matches('/');
        if !prefix.is_empty() {
            let parent = prefix.rfind('/').map_or("", |i| &prefix[..=i]).to_owned();
            self.open(&parent);
        }
    }

    pub fn show_as(&mut self, grid: bool) {
        let changed = grid != self.grid;
        if let Some(f) = self.folder_mut().filter(|_| changed) {
            if grid {
                f.picked = f.table.selected().map(str::to_owned).collect();
                f.picked_from = f.table.cursor().map(str::to_owned);
            } else {
                // The table can only be told to select one row.
                let only = (f.picked.len() == 1).then(|| f.picked.iter().next().cloned()).flatten();
                f.clear_selection();
                if let Some(key) = only {
                    f.table.select(key);
                }
            }
        }
        self.grid = grid;
    }

    pub fn pick(&mut self, key: &str, mods: Mods) {
        if let Some(f) = self.folder_mut() {
            f.pick(key, mods);
        }
        self.select(key);
    }

    pub fn downloading(&self) -> bool {
        self.download.as_ref().is_some_and(|d| d.result.is_none())
    }

    /// Asks where to save the selected files, then starts.
    pub fn ask_download(&mut self, tx: &mut Tx) {
        let Some(f) = self.folder() else { return };
        let picks = f.selected(self.grid);
        let target = f.target.clone();
        if picks.is_empty() || self.downloading() {
            return;
        }
        let mut options = FileDialogOptions { directory: self.last_folder.clone(), ..FileDialogOptions::new() };
        if let [one] = picks.as_slice() && !rows::is_folder(one) {
            options.title = "Save file".into();
            options.file_name = Some(local_name(one.key.rsplit('/').next().unwrap_or_default()));
            tx.save_file(options, |s: &mut State, answer, _: &mut Tx| s.start_download(target, picks, answer.map(|p| p.map(To::File)).map_err(|e| e.0)));
        } else {
            options.title = "Choose a folder to save in".into();
            tx.open_folder(options, |s: &mut State, answer, _: &mut Tx| s.start_download(target, picks, answer.map(|p| p.map(To::Folder)).map_err(|e| e.0)));
        }
    }

    #[cfg(debug_assertions)]
    pub fn download_to(&mut self, to: To) {
        let Some(f) = self.folder() else { return };
        let (target, picks) = (f.target.clone(), f.selected(self.grid));
        self.start_download(target, picks, Ok(Some(to)));
    }

    fn start_download(&mut self, target: Target, picks: Vec<Entry>, to: Result<Option<To>, String>) {
        // Signed out while the dialog was open.
        if self.session.is_none() {
            return;
        }
        let progress = Arc::<Progress>::default();
        match to {
            Ok(None) => {}
            Err(e) => self.download = Some(Download { progress, folder: PathBuf::new(), result: Some(Err(e)) }),
            Ok(Some(to)) => {
                let folder = match &to {
                    To::File(path) => path.parent().unwrap_or(Path::new("")).to_owned(),
                    To::Folder(path) => path.clone(),
                };
                self.last_folder = Some(folder.clone());
                self.work.download(target, picks, to, progress.clone());
                self.download = Some(Download { progress, folder, result: None });
            }
        }
    }

    /// Cancels it, or clears the result away.
    pub fn end_download(&mut self) {
        self.work.cancel(Kind::Download);
        self.download = None;
    }

    /// A row or tile was selected: show it below if it is one file.
    pub fn select(&mut self, key: &str) {
        let grid = self.grid;
        let Some(s) = &mut self.session else { return };
        let Some(f) = &s.folder else { return };
        if f.selected_len(grid) != 1 {
            return;
        }
        let Some(entry) = f.entries.iter().find(|e| e.key == key && !rows::is_folder(e)) else { return };
        if s.viewer.as_ref().is_some_and(|v| v.key == key && v.error.is_none()) {
            return;
        }
        s.viewer = Some(Viewer {
            target: f.target.clone(), key: key.to_owned(), bytes: Arc::default(), total: entry.size,
            text: Some(Text::default()), loading: false, error: None,
        });
        self.work.cancel(Kind::View);
        // There is no first byte to ask for in an empty file.
        if entry.size > 0 {
            self.read_more();
        }
    }

    pub fn read_more(&mut self) {
        let Some(v) = self.session.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        v.loading = true;
        v.error = None;
        let len = if v.bytes.is_empty() { FIRST_READ } else { NEXT_READ };
        self.work.view(v.target.clone(), v.key.clone(), v.bytes.clone(), len, self.formatted);
    }

    pub fn toggle_format(&mut self) {
        let Some(v) = self.session.as_mut().and_then(|s| s.viewer.as_mut()) else { return };
        self.formatted = !self.formatted;
        v.loading = true;
        self.work.lay_out(v.key.clone(), v.bytes.clone(), v.total, self.formatted);
    }

    /// Takes in finished work. True if anything on screen changed.
    pub fn receive(&mut self) -> bool {
        let mut changed = false;
        let mut new_rows = false;
        while let Some(message) = self.work.next() {
            changed = true;
            match message {
                Message::SignedIn(Err(e)) => {
                    self.login.busy = false;
                    self.login.error = Some(e);
                }
                Message::SignedIn(Ok(signed)) => {
                    let l = &mut self.login;
                    l.busy = false;
                    let id = if l.public { "public" } else { l.key_id.text.trim() };
                    let name = format!("{id}@{}", l.endpoint.text.trim());
                    l.not_saved = None;
                    if l.remember {
                        self.work.remember(Some(l.sign_in()));
                    }
                    // The client has the keys now; don't keep a second copy in the form.
                    l.secret = TextEdit::new("").secure();
                    self.session = Some(Session {
                        account: signed.account, name, buckets: signed.buckets, bucket_filter: TextEdit::new(""),
                        bucket: signed.opened.as_ref().map(|(t, _)| t.bucket.clone()),
                        bucket_error: None, folder: None, viewer: None,
                    });
                    if let Some(opened) = signed.opened {
                        self.opened(opened);
                    }
                }
                Message::Opened(Ok(opened)) => self.opened(opened),
                Message::Opened(Err(e)) => {
                    if let Some(s) = &mut self.session {
                        s.bucket_error = Some(e);
                    }
                }
                Message::Content(result) => {
                    let Some(v) = self.session.as_mut().and_then(|s| s.viewer.as_mut()) else { continue };
                    v.loading = false;
                    match result {
                        Ok(c) => (v.bytes, v.total, v.text) = (c.bytes, c.total, c.text),
                        Err(e) => v.error = Some(e),
                    }
                }
                Message::Recalled(found) => {
                    let l = &mut self.login;
                    match found {
                        Remembered::Nothing => {}
                        Remembered::Off => l.remember = false,
                        // Never over something typed meanwhile.
                        Remembered::On(s) => {
                            let same = l.key_id.text.is_empty() || l.key_id.text.trim() == s.key_id;
                            if same && l.secret.text.is_empty() && !l.busy && self.session.is_none() {
                                l.fill(s);
                            }
                        }
                    }
                }
                Message::NotRemembered(e) => self.login.not_saved = Some(format!("Couldn't save this sign-in: {e}")),
                Message::Downloading => {}
                Message::Downloaded(result) => {
                    if let Some(d) = &mut self.download {
                        d.result = Some(result);
                    }
                }
                about_folder => {
                    if let Some(f) = self.folder_mut() {
                        f.receive(about_folder, &mut new_rows);
                    }
                }
            }
        }
        // Once per batch of messages: sorting is the slow part with many files.
        if new_rows && let Some(f) = self.folder_mut() {
            f.got_rows();
        }
        changed
    }
}
