//! S3 listing engine: one page at a time, or many key ranges at once.
pub mod download;
pub mod login;
pub mod saved;

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use aws_sdk_s3::Client;
use tokio::task::JoinSet;

/// About how many new ranges to guess after a single page.
const FANOUT: usize = 48;
/// After this many keys from different places, a position that never changed is taken as fixed.
const ENOUGH_SAMPLES: usize = 8;
/// Guesses checked at once, per page download allowed. A check is ~0.5 KB, a page ~300 KB.
const CHECKS_PER_PAGE: usize = 2;
const PAGE: i32 = 1000;
/// The first page is small so something shows quickly, and guessing can start sooner.
const FIRST_PAGE: i32 = 100;

/// A file, or a folder when the key ends in `/`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    pub key: String,
    pub size: u64,
    /// Seconds since 1970; 0 for folders.
    pub modified: i64,
}

#[derive(Clone)]
pub struct Target {
    pub client: Client,
    /// For first pages and one-at-a-time listings. Must have its own connections: after a parallel
    /// listing fills the line, the ones it used stay slow for several requests.
    pub quick: Client,
    pub bucket: String,
    pub prefix: String,
    /// true: everything under the prefix. false: one folder level, as a browser shows it.
    pub recursive: bool,
    /// Stop after about this many requests, since each one is billed.
    pub max_requests: usize,
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub requests: usize,
    /// Entries downloaded, including ones thrown away for falling outside their range.
    pub received: u64,
    pub first_page: Duration,
    pub total: Duration,
    /// The request cap stopped the listing early.
    pub capped: bool,
}

/// Keys in `(start, end]`. `token` continues a range that already returned a page.
#[derive(Default, Clone)]
struct Range {
    start: Option<String>,
    token: Option<String>,
    end: Option<String>,
}

struct Page {
    /// Files and folders, sorted by key.
    items: Vec<Entry>,
    next: Option<String>,
}

async fn fetch(client: &Client, t: &Target, Range { start, token, .. }: Range, max_keys: i32) -> Result<Page> {
    let out = client
        .list_objects_v2()
        .bucket(&t.bucket)
        .prefix(&t.prefix)
        .max_keys(max_keys)
        .set_delimiter((!t.recursive).then(|| "/".into()))
        .set_start_after(if token.is_none() { start } else { None })
        .set_continuation_token(token)
        .send()
        .await
        .context("ListObjectsV2 failed")?;
    let next = if out.is_truncated() == Some(true) {
        Some(out.next_continuation_token.context("truncated page without a token")?)
    } else {
        None
    };
    let mut items = Vec::with_capacity(max_keys as usize);
    for o in out.contents.unwrap_or_default() {
        let size = o.size.unwrap_or(0).max(0) as u64;
        let modified = o.last_modified.map_or(0, |d| d.secs());
        items.push(Entry { key: o.key.context("object without a key")?, size, modified });
    }
    for p in out.common_prefixes.unwrap_or_default() {
        items.push(Entry { key: p.prefix.context("folder without a name")?, size: 0, modified: 0 });
    }
    items.sort_unstable();
    Ok(Page { items, next })
}

/// Opens connections ahead of time, so the first listing doesn't wait for handshakes.
/// Failures are ignored: the listing itself will retry and report them.
pub async fn connect(t: &Target, connections: usize) {
    let mut all = JoinSet::new();
    for i in 0..=connections {
        let t = t.clone();
        let client = if i == 0 { t.quick.clone() } else { t.client.clone() };
        all.spawn(async move { fetch(&client, &t, Range::default(), 1).await });
    }
    while all.join_next().await.is_some() {}
}

/// Cuts at every page of an earlier listing. If the bucket changed since, the ranges still cover
/// every key; they are just less even.
fn ranges_from(saved: &[Entry]) -> VecDeque<Range> {
    let mut ranges = VecDeque::new();
    let mut start = None;
    for e in saved.iter().skip(PAGE as usize - 1).step_by(PAGE as usize) {
        // S3 would list a folder again when starting after its name, so cut just past its contents.
        let cut = match e.key.strip_suffix('/') {
            Some(name) => format!("{name}0"),
            None => e.key.clone(),
        };
        ranges.push_back(Range { start: start.replace(cut.clone()), token: None, end: Some(cut) });
    }
    ranges.push_back(Range { start, token: None, end: None });
    ranges
}

/// Lists the target, sorted by key, with up to `concurrency` pages downloading at once.
/// 1 is the plain sequential listing. `saved` is an earlier listing of the same target, or empty.
pub async fn list(t: &Target, concurrency: usize, saved: &[Entry]) -> Result<(Vec<Entry>, Stats)> {
    list_with(t, concurrency, saved, |_| {}).await
}

/// Like [`list`], and hands over each page as it arrives. Pages come in any order, never overlapping.
/// Drop the future to cancel.
pub async fn list_with(
    t: &Target,
    concurrency: usize,
    saved: &[Entry],
    mut on_page: impl FnMut(&[Entry]),
) -> Result<(Vec<Entry>, Stats)> {
    let began = Instant::now();
    let mut stats = Stats::default();
    let mut seen = Alphabet::default();
    let concurrency = concurrency.max(1);
    let mut entries = Vec::with_capacity(saved.len());
    let mut queue = ranges_from(saved);
    // Guessed ranges. Most of a slow link would go to pages of wrong guesses, so check them first.
    let mut guesses: VecDeque<Range> = VecDeque::new();
    let (mut pages, mut checks) = (0, 0);
    let mut running = JoinSet::new();
    loop {
        while stats.requests < t.max_requests {
            let (range, check) = if pages < concurrency && !queue.is_empty() {
                pages += 1;
                (queue.pop_front().unwrap(), false)
            } else if checks < concurrency * CHECKS_PER_PAGE && !guesses.is_empty() {
                checks += 1;
                (guesses.pop_front().unwrap(), true)
            } else {
                break;
            };
            stats.requests += 1;
            let size = match () {
                _ if check => 1,
                _ if stats.requests == 1 && concurrency > 1 && saved.is_empty() => FIRST_PAGE,
                _ => PAGE,
            };
            let t = t.clone();
            let client = if concurrency == 1 || stats.requests == 1 { t.quick.clone() } else { t.client.clone() };
            running.spawn(async move {
                let page = fetch(&client, &t, range.clone(), size).await;
                (range, size, page)
            });
        }
        let Some(done) = running.join_next().await else { break };
        let (mut range, size, page) = done?;
        let page = page?;
        stats.received += page.items.len() as u64;
        if size == 1 {
            checks -= 1;
            if let Some(Entry { key, .. }) = page.items.first() {
                seen.learn(key);
                if range.end.as_ref().is_none_or(|end| key <= end) {
                    queue.push_back(range);
                }
            }
            continue;
        }
        pages -= 1;
        if stats.first_page.is_zero() {
            stats.first_page = began.elapsed();
        }
        // Where the page ends and what it spans, kept for guessing before the entries move out.
        let span = page.items.first().zip(page.items.last()).map(|(a, b)| (a.key.clone(), b.key.clone()));
        let mut past_end = false;
        let had = entries.len();
        for entry in page.items {
            match range.end.as_ref().map(|end| entry.key.cmp(end)) {
                Some(Ordering::Greater) => {
                    past_end = true;
                    break;
                }
                Some(Ordering::Equal) => past_end = true,
                _ => {}
            }
            entries.push(entry);
        }
        if entries.len() > had {
            on_page(&entries[had..]);
        }
        let Some(token) = page.next.filter(|_| !past_end) else { continue };
        range.token = Some(token);

        let Some((first, last)) = span else {
            queue.push_front(range);
            continue;
        };
        seen.learn(&first);
        seen.learn(&last);
        let mut points = seen.split(&t.prefix, &first, &last, size, range.end.as_deref());
        if concurrency > 1 && points.is_empty() && range.end.is_some() {
            // Probably finished: make sure with a check, not with a page of the next range's keys.
            guesses.push_front(range);
            continue;
        }
        let busy = pages + queue.len() + checks + guesses.len() + 1;
        // Keep a backlog, so a finished download always has another range to start.
        if concurrency == 1 || busy >= concurrency * 2 {
            points.clear();
        }
        // Cut (last, end] at each point: this range keeps the first piece.
        let mut end = range.end.take();
        for p in points.into_iter().rev() {
            guesses.push_back(Range { start: Some(p.clone()), token: None, end });
            end = Some(p);
        }
        range.end = end;
        queue.push_front(range);
    }
    stats.capped = !queue.is_empty() || !guesses.is_empty();
    entries.sort_unstable();
    stats.total = began.elapsed();
    Ok((entries, stats))
}

/// Characters seen at each position, used to guess where the remaining keys are.
/// A bad guess costs one small request; it can never lose or repeat a key.
#[derive(Default)]
struct Alphabet {
    seen: HashMap<usize, BTreeSet<u8>>,
    samples: usize,
}

impl Alphabet {
    fn learn(&mut self, key: &str) {
        self.samples += 1;
        for (i, b) in key.bytes().enumerate().filter(|(_, b)| b.is_ascii_graphic() && *b != b'/') {
            self.seen.entry(i).or_default().insert(b);
        }
    }

    /// Characters after `here` worth trying at position `d`.
    fn next(&self, d: usize, here: u8, starts_name: bool) -> BTreeSet<u8> {
        let mut out = self.seen.get(&d).cloned().unwrap_or_default();
        let varies = out.len() > 1;
        match here {
            b'0'..=b'9' if varies || self.samples < ENOUGH_SAMPLES => out.extend(b"123456789Aa"),
            b'a'..=b'z' if varies => out.extend(b'a'..=b'z'),
            b'A'..=b'Z' if varies => out.extend(b'A'..=b'Z'),
            // Letters are mostly fixed text; one guess finds the next name, if there is one.
            b'a'..=b'y' | b'A'..=b'Y' if starts_name => _ = out.insert(here + 1),
            _ => {}
        }
        out.retain(|c| *c > here);
        out
    }

    /// Sorted cut points strictly between `last` and `end`.
    fn split(&self, prefix: &str, first: &str, last: &str, page: i32, end: Option<&str>) -> Vec<String> {
        // Cutting where the page itself changed would give pieces of under one page.
        let same = first.bytes().zip(last.bytes()).take_while(|(a, b)| a == b).count();
        // A small page changes one position later than a full one would.
        let same = if page < PAGE { same.saturating_sub(1) } else { same };
        let mut points = BTreeSet::new();
        for d in prefix.len()..last.len().min(same) {
            // Earlier positions make bigger pieces, so they go first.
            if points.len() >= FANOUT {
                break;
            }
            let here = last.as_bytes()[d];
            if !here.is_ascii() {
                continue;
            }
            let starts_name = d == prefix.len() || last.as_bytes()[d - 1] == b'/';
            for c in self.next(d, here, starts_name) {
                let p = format!("{}{}", &last[..d], c as char);
                if end.is_none_or(|e| p.as_str() < e) {
                    points.insert(p);
                }
            }
        }
        points.into_iter().collect()
    }
}
