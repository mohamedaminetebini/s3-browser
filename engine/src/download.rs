//! Saves files and whole folders to disk, several at once.
use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use tokio::task::JoinSet;

use crate::login::explain;
use crate::{Entry, Target, list};

/// Files downloading at once. Small files mostly wait for an answer, so this is more than for lists.
const AT_ONCE: usize = 16;
/// Tries in a row that bring nothing before a file is given up.
const TRIES: usize = 4;
/// After this many failed files something bigger is wrong, and every request is billed.
const MAX_FAILURES: usize = 20;

pub enum To {
    /// One file, under exactly this name, replacing what is there.
    File(PathBuf),
    /// Into this folder, never replacing anything.
    Folder(PathBuf),
}

/// Kept up to date while downloading. Totals are 0 until all files are known.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub files_done: AtomicU64,
    pub bytes: AtomicU64,
    pub bytes_done: AtomicU64,
}

#[derive(Debug, Default)]
pub struct Report {
    pub saved: usize,
    /// Not saved, whether they failed or weren't tried any more.
    pub missing: usize,
    pub first_error: Option<String>,
}

struct Job {
    key: String,
    size: u64,
    path: PathBuf,
}

/// Picks are files or folders (keys ending in `/`). Drop the future to cancel: finished files stay,
/// half-finished ones are removed.
pub async fn download(t: &Target, picks: Vec<Entry>, to: To, progress: Arc<Progress>) -> Result<Report> {
    let jobs = plan(t, picks, to).await?;
    let total = jobs.len();
    progress.files.store(total as u64, Relaxed);
    progress.bytes.store(jobs.iter().map(|j| j.size).sum(), Relaxed);

    let jobs = Arc::new(Mutex::new(VecDeque::from(jobs)));
    let failures = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut workers = JoinSet::new();
    for _ in 0..AT_ONCE.min(total) {
        let (t, jobs, failures, progress) = (t.clone(), jobs.clone(), failures.clone(), progress.clone());
        workers.spawn(async move {
            loop {
                let next = jobs.lock().unwrap().pop_front();
                let Some(job) = next else { break };
                match fetch(&t, &job, &progress).await {
                    Ok(()) => _ = progress.files_done.fetch_add(1, Relaxed),
                    Err(e) => {
                        let mut failures = failures.lock().unwrap();
                        failures.push(format!("{}: {e:#}", job.key));
                        if failures.len() >= MAX_FAILURES {
                            jobs.lock().unwrap().clear();
                        }
                    }
                }
            }
        });
    }
    while let Some(done) = workers.join_next().await {
        done?;
    }
    let saved = progress.files_done.load(Relaxed) as usize;
    let first_error = failures.lock().unwrap().first().cloned();
    Ok(Report { saved, missing: total - saved, first_error })
}

/// Finds every file and gives each its own place on disk.
async fn plan(t: &Target, picks: Vec<Entry>, to: To) -> Result<Vec<Job>> {
    let folder = match to {
        To::Folder(folder) => folder,
        To::File(path) => {
            let Ok([Entry { key, size, .. }]) = <[Entry; 1]>::try_from(picks) else { bail!("pick one file") };
            return Ok(vec![Job { key, size, path }]);
        }
    };
    let mut names = Names::default();
    let mut jobs = vec![];
    for pick in picks {
        let name = pick.key.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        let place = names.claim(folder.join(local_name(name)), true);
        if !pick.key.ends_with('/') {
            jobs.push(Job { key: pick.key, size: pick.size, path: place });
            continue;
        }
        let inside = Target { prefix: pick.key.clone(), recursive: true, ..t.clone() };
        let (entries, stats) = list(&inside, 8, &[]).await?;
        if stats.capped {
            bail!("{} has too many files to download in one go", pick.key);
        }
        // Folder markers are empty objects; the folder itself appears with its first file.
        let files: Vec<_> = entries.into_iter().filter(|e| !e.key.ends_with('/')).collect();
        let place_of = |key: &str| key[pick.key.len()..].split('/').map(local_name).fold(place.clone(), |p, part| p.join(part));
        // S3 can hold both `a` and `a/b`; a disk can't, so folders get their names first.
        for e in &files {
            let path = place_of(&e.key);
            for dir in path.ancestors().skip(1).take_while(|d| *d != place) {
                names.taken.insert(lower(dir));
            }
        }
        for e in files {
            jobs.push(Job { path: names.claim(place_of(&e.key), false), key: e.key, size: e.size });
        }
    }
    Ok(jobs)
}

#[derive(Default)]
struct Names {
    /// Lowercase, because Windows sees `A.log` and `a.log` as one file.
    taken: HashSet<String>,
}

fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

impl Names {
    /// `x.log`, or `x (2).log` and so on if that is taken.
    fn claim(&mut self, wanted: PathBuf, check_disk: bool) -> PathBuf {
        let name = wanted.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => name.split_at(i),
            _ => (name.as_str(), ""),
        };
        let mut path = wanted.clone();
        let mut n = 2;
        while self.taken.contains(&lower(&path)) || check_disk && path.exists() {
            path = wanted.with_file_name(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        self.taken.insert(lower(&path));
        path
    }
}

/// A name Windows accepts, for one part of a key. Can't lead out of the chosen folder.
pub fn local_name(part: &str) -> String {
    let mut name: String = part
        .chars()
        .take(200)
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    // Windows drops dots and spaces at the end; `..` would be the parent folder.
    let kept = name.trim_end_matches(['.', ' ']).len();
    let dropped = name.len() - kept;
    name.truncate(kept);
    name.extend(std::iter::repeat_n('_', dropped));
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n));
    if name.is_empty() || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        name.insert(0, '_');
    }
    name
}

/// Removes the unfinished file unless it was finished.
struct Unfinished {
    file: Option<File>,
    path: PathBuf,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        // Closed first: Windows can't delete an open file.
        if self.file.take().is_some() {
            _ = fs::remove_file(&self.path);
        }
    }
}

async fn fetch(t: &Target, job: &Job, progress: &Progress) -> Result<()> {
    let folder = job.path.parent().context("no folder to save in")?;
    fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    // A name of its own, so a half file never looks like a whole one.
    let mut part = job.path.clone().into_os_string();
    part.push(".s3part");
    let path = PathBuf::from(part);
    let file = File::create(&path).with_context(|| format!("can't write {}", path.display()))?;
    let mut out = Unfinished { file: Some(file), path };

    let mut have = 0u64;
    let mut version = None;
    let mut tries = 0;
    loop {
        let mut get = t.client.get_object().bucket(&t.bucket).key(&job.key);
        if have > 0 {
            // Carry on where it stopped, unless the file was replaced meanwhile.
            get = get.range(format!("bytes={have}-")).set_if_match(version.clone());
        }
        let mut answer = get.send().await.map_err(|e| explain(&e))?;
        if have > 0 && !answer.content_range().is_some_and(|r| r.starts_with(&format!("bytes {have}-"))) {
            bail!("the connection was lost, and the server can't continue a download");
        }
        version = version.or(answer.e_tag.take());
        let failed = loop {
            match answer.body.next().await {
                None => break None,
                Some(Err(e)) => break Some(e),
                Some(Ok(bytes)) => {
                    out.file.as_mut().expect("still open").write_all(&bytes).context("can't write to the disk")?;
                    have += bytes.len() as u64;
                    progress.bytes_done.fetch_add(bytes.len() as u64, Relaxed);
                    tries = 0;
                }
            }
        };
        let Some(e) = failed else { break };
        tries += 1;
        // Without a version there is no telling whether the rest belongs to the same file.
        if tries >= TRIES || have > 0 && version.is_none() {
            return Err(e).context("the connection was lost");
        }
    }
    drop(out.file.take());
    fs::rename(&out.path, &job.path).inspect_err(|_| _ = fs::remove_file(&out.path)).with_context(|| format!("can't save {}", job.path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_on_windows() {
        for (key, name) in [
            ("a.log", "a.log"), ("2026-12-22T21:04:11Z.log", "2026-12-22T21_04_11Z.log"), ("..", "__"), (".", "_"), ("", "_"),
            (r"..\..\x", r".._.._x"), ("C:", "C_"), ("end. ", "end__"), ("con.txt", "_con.txt"), ("COM1", "_COM1"), ("COM10", "COM10"), ("é", "é"),
        ] {
            assert_eq!(local_name(key), name, "{key}");
        }
    }

    #[test]
    fn same_names_get_a_number() {
        let mut names = Names::default();
        let mut claim = |n: &str| names.claim(PathBuf::from(n), false).to_string_lossy().into_owned();
        assert_eq!([claim("A.log"), claim("a.log"), claim("a.LOG"), claim(".env"), claim(".env")], ["A.log", "a (2).log", "a (3).LOG", ".env", ".env (2)"]);
    }
}
