//! S3 and disk work, off the UI thread. Results come back as messages.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use s3_speed::download::{Progress, Report, To, download};
use s3_speed::login::{Access, Account, read};
use s3_speed::{Entry, Stats, Target, connect, list_with, saved};
use tokio::{runtime::Runtime, task::AbortHandle};

use crate::content::{self, Text};
use crate::remember::{self, Remembered, SignIn};

/// Pages downloading at once.
const CONCURRENCY: usize = 8;

/// An opened bucket and its region.
pub type Opened = (Target, String);

pub struct SignedIn {
    pub account: Account,
    pub buckets: Vec<String>,
    /// Set when one bucket was asked for.
    pub opened: Option<Opened>,
}

pub struct Content {
    pub bytes: Arc<Vec<u8>>,
    pub total: u64,
    /// `None` if the file isn't text.
    pub text: Option<Text>,
}

pub enum Message {
    SignedIn(Result<SignedIn, String>),
    Opened(Result<Opened, String>),
    /// The copy saved on disk by an earlier visit.
    Saved(Vec<Entry>),
    Page(Vec<Entry>),
    Listed(Result<(Vec<Entry>, Stats), String>),
    Content(Result<Content, String>),
    /// The shared `Progress` has moved on.
    Downloading,
    Downloaded(Result<Report, String>),
    Recalled(Remembered),
    /// Saving the sign-in went wrong.
    NotRemembered(String),
}

/// This app's own folder for things it can do without.
pub fn cache_dir() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) { var("LOCALAPPDATA") } else { var("XDG_CACHE_HOME").or_else(|| Some(var("HOME")?.join(".cache"))) };
    Some(base?.join("s3-browser"))
}

/// Jobs of one kind replace each other; different kinds run side by side.
#[derive(Clone, Copy)]
pub enum Kind {
    Browse,
    View,
    Download,
    Remember,
}

pub struct Work {
    runtime: Runtime,
    waker: Arc<OnceLock<rune::Waker>>,
    send: mpsc::Sender<(Kind, u64, Message)>,
    receive: mpsc::Receiver<(Kind, u64, Message)>,
    /// Number of the newest job of each kind; messages from older ones are dropped.
    current: [u64; 4],
    running: [Option<AbortHandle>; 4],
    /// Where saved listings live.
    pub saved: Option<PathBuf>,
    /// Where the last sign-in is kept.
    pub store: rune::credentials::Credentials,
}

impl Default for Work {
    fn default() -> Self {
        let (send, receive) = mpsc::channel();
        Work {
            runtime: Runtime::new().expect("can't start background threads"),
            waker: Arc::default(),
            send,
            receive,
            current: [0; 4],
            running: [None, None, None, None],
            saved: cache_dir().map(|d| d.join("listings")),
            store: rune::credentials::Credentials::system(),
        }
    }
}

impl Work {
    pub fn set_waker(&mut self, waker: rune::Waker) {
        _ = self.waker.set(waker);
    }

    pub fn cancel(&mut self, kind: Kind) {
        self.current[kind as usize] += 1;
        if let Some(job) = self.running[kind as usize].take() {
            job.abort();
        }
    }

    fn start<F: Future<Output = ()> + Send + 'static>(&mut self, kind: Kind, job: impl FnOnce(Reply) -> F) {
        self.cancel(kind);
        let reply = Reply { kind, job: self.current[kind as usize], send: self.send.clone(), waker: self.waker.clone() };
        self.running[kind as usize] = Some(self.runtime.spawn(job(reply)).abort_handle());
    }

    pub fn next(&mut self) -> Option<Message> {
        loop {
            let (kind, job, message) = self.receive.try_recv().ok()?;
            if job == self.current[kind as usize] {
                return Some(message);
            }
        }
    }

    /// Opens `bucket`, or lists all buckets if there is none.
    pub fn sign_in(&mut self, access: Access, region: Option<String>, endpoint: Option<String>, bucket: Option<String>) {
        self.start(Kind::Browse, |reply| async move {
            let account = Account::new(access, region, endpoint).await;
            let found = match bucket {
                Some(b) => account.open(&b, "").await.map(|opened| (vec![b], Some(opened))),
                None => account.buckets().await.map(|buckets| (buckets, None)),
            };
            reply.send(Message::SignedIn(
                found.map(|(buckets, opened)| SignedIn { account, buckets, opened }).map_err(|e| format!("{e:#}")),
            ));
        });
    }

    pub fn open_bucket(&mut self, account: Account, bucket: String) {
        self.start(Kind::Browse, |reply| async move {
            reply.send(Message::Opened(account.open(&bucket, "").await.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Opens connections for the first big folder without holding up the listing.
    pub fn warm_up(&self, target: &Target) {
        let target = target.clone();
        self.runtime.spawn(async move { connect(&target, CONCURRENCY).await });
    }

    /// Lists one folder: the saved copy first if there is one, then S3.
    pub fn list(&mut self, target: Target, account: &str) {
        let path = self.saved.as_ref().map(|dir| dir.join(saved_name(&target, account)));
        self.start(Kind::Browse, |reply| async move {
            let old = path.as_ref().and_then(|p| saved::load(p).ok()).unwrap_or_default();
            let have_old = !old.is_empty();
            if have_old {
                reply.send(Message::Saved(old.clone()));
            }
            let listed = list_with(&target, CONCURRENCY, &old, |page| {
                // With a saved copy on screen, swap in the new list once it is complete.
                if !have_old {
                    reply.send(Message::Page(page.to_vec()));
                }
            })
            .await;
            if let (Ok((entries, stats)), Some(path)) = (&listed, &path) && !stats.capped {
                // Only a cache: failing to write it just makes the next visit slower.
                _ = path.parent().map(std::fs::create_dir_all);
                _ = saved::save(path, entries);
            }
            reply.send(Message::Listed(listed.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Downloads the next `len` bytes of a file after the ones in `have`.
    pub fn view(&mut self, target: Target, key: String, have: Arc<Vec<u8>>, len: u64, formatted: bool) {
        self.start(Kind::View, |reply| async move {
            // Holding an arrow key passes over many files; only fetch where it stops.
            tokio::time::sleep(Duration::from_millis(60)).await;
            let content = read(&target, &key, have.len() as u64, len).await.map(|(more, total)| {
                let mut bytes = Arc::unwrap_or_clone(have);
                bytes.extend(more);
                let text = content::text(&key, &bytes, bytes.len() as u64 >= total, formatted);
                Content { bytes: Arc::new(bytes), total, text }
            });
            reply.send(Message::Content(content.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Looks up the last sign-in.
    pub fn recall(&mut self) {
        let store = self.store.clone();
        self.start(Kind::Remember, |reply| async move {
            if let Ok(found) = tokio::task::spawn_blocking(move || remember::load(&store)).await {
                reply.send(Message::Recalled(found));
            }
        });
    }

    pub fn remember(&mut self, sign_in: Option<SignIn>) {
        let store = self.store.clone();
        self.start(Kind::Remember, |reply| async move {
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || remember::save(&store, sign_in.as_ref())).await {
                reply.send(Message::NotRemembered(e.to_string()));
            }
        });
    }

    pub fn download(&mut self, target: Target, picks: Vec<Entry>, to: To, progress: Arc<Progress>) {
        self.start(Kind::Download, |reply| async move {
            let mut job = std::pin::pin!(download(&target, picks, to, progress));
            let report = loop {
                tokio::select! {
                    report = &mut job => break report,
                    () = tokio::time::sleep(Duration::from_millis(100)) => reply.send(Message::Downloading),
                }
            };
            reply.send(Message::Downloaded(report.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Lays out what is already downloaded again, formatted or as it is in the file.
    pub fn lay_out(&mut self, key: String, bytes: Arc<Vec<u8>>, total: u64, formatted: bool) {
        self.start(Kind::View, |reply| async move {
            let text = content::text(&key, &bytes, bytes.len() as u64 >= total, formatted);
            reply.send(Message::Content(Ok(Content { bytes, total, text })));
        });
    }
}

struct Reply {
    kind: Kind,
    job: u64,
    send: mpsc::Sender<(Kind, u64, Message)>,
    waker: Arc<OnceLock<rune::Waker>>,
}

impl Reply {
    fn send(&self, message: Message) {
        _ = self.send.send((self.kind, self.job, message));
        if let Some(wake) = self.waker.get() {
            wake();
        }
    }
}

/// `account` keeps one set of keys from showing what another was allowed to list.
fn saved_name(t: &Target, account: &str) -> String {
    let mut h = DefaultHasher::new();
    (account, &t.bucket, &t.prefix).hash(&mut h);
    format!("{:016x}.list", h.finish())
}
