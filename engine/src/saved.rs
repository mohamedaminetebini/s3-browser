//! Listings saved on disk, so a folder seen before opens at once.
use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};

use crate::Entry;

const MAGIC: &[u8] = b"S3LIST1\n";

pub fn save(path: &Path, entries: &[Entry]) -> Result<()> {
    let mut out = MAGIC.to_vec();
    out.extend((entries.len() as u64).to_le_bytes());
    for e in entries {
        out.extend((e.key.len() as u32).to_le_bytes());
        out.extend(e.size.to_le_bytes());
        out.extend(e.modified.to_le_bytes());
        out.extend(e.key.as_bytes());
    }
    // Write aside and rename, so a crash can't leave half a listing.
    let part = path.with_extension("part");
    fs::write(&part, out)?;
    fs::rename(&part, path)?;
    Ok(())
}

pub fn load(path: &Path) -> Result<Vec<Entry>> {
    let data = fs::read(path)?;
    let mut rest = data.strip_prefix(MAGIC).context("not a saved listing")?;
    let mut take = |n: usize| -> Result<&[u8]> {
        let (head, tail) = rest.split_at_checked(n).context("saved listing is cut short")?;
        rest = tail;
        Ok(head)
    };
    let count = u64::from_le_bytes(take(8)?.try_into()?) as usize;
    let mut entries = Vec::with_capacity(count.min(data.len() / 20));
    for _ in 0..count {
        let len = u32::from_le_bytes(take(4)?.try_into()?) as usize;
        let size = u64::from_le_bytes(take(8)?.try_into()?);
        let modified = i64::from_le_bytes(take(8)?.try_into()?);
        entries.push(Entry { key: str::from_utf8(take(len)?)?.to_owned(), size, modified });
    }
    ensure!(rest.is_empty(), "saved listing has extra data");
    Ok(entries)
}
