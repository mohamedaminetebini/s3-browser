//! Runs the engine against a fake S3 with a fixed delay per request and a shared download speed.
use std::{collections::{BTreeSet, HashMap}, sync::Arc, time::Duration};

use aws_sdk_s3::{Client, config::{BehaviorVersion, Credentials, Region}};
use axum::{Router, extract::{Query, State}, routing::get};
use s3_speed::{Entry, Target, list, list_with, saved};

const DELAY: Duration = Duration::from_millis(100);
/// Real S3 sends about 300 bytes per entry, uncompressed.
const ENTRY_TIME: Duration = Duration::from_micros(300 * 8 / 50); // 50 Mbit/s

struct Fake { keys: BTreeSet<String>, link: tokio::sync::Mutex<()> }

async fn handler(State(fake): State<Arc<Fake>>, Query(q): Query<HashMap<String, String>>) -> String {
    tokio::time::sleep(DELAY).await;
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (prefix, delim) = (get("prefix"), get("delimiter"));
    let after = q.get("continuation-token").cloned().unwrap_or_else(|| get("start-after"));
    let resumed = q.contains_key("continuation-token");
    let max: usize = q.get("max-keys").map_or(1000, |m| m.parse().unwrap());
    let mut names: Vec<(String, bool)> = vec![];
    let mut truncated = false;
    for k in fake.keys.range(prefix.clone().max(after.clone())..) {
        if !k.starts_with(&prefix) { break }
        if *k <= after { continue }
        let folder = (!delim.is_empty()).then(|| k[prefix.len()..].find(&delim)).flatten()
            .map(|i| k[..prefix.len() + i + 1].to_owned());
        // A token resumes after the whole folder; start-after compares real keys only, like S3.
        if resumed && folder.as_ref() == Some(&after) { continue }
        let item = folder.map_or((k.clone(), false), |f| (f, true));
        if names.last() == Some(&item) { continue }
        if names.len() == max { truncated = true; break }
        names.push(item);
    }
    {
        let _turn = fake.link.lock().await;
        tokio::time::sleep(ENTRY_TIME * names.len() as u32).await;
    }
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
    let mut xml = format!("<ListBucketResult><IsTruncated>{truncated}</IsTruncated>");
    if truncated {
        xml += &format!("<NextContinuationToken>{}</NextContinuationToken>", esc(&names.last().unwrap().0));
    }
    for (n, folder) in &names {
        xml += &if *folder { format!("<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>", esc(n)) }
            else { format!("<Contents><Key>{}</Key><Size>{}</Size></Contents>", esc(n), n.len()) };
    }
    xml + "</ListBucketResult>"
}

async fn check(name: &str, keys: impl IntoIterator<Item = String>, prefix: &str, recursive: bool, expected: u64) -> f64 {
    let keys: BTreeSet<String> = keys.into_iter().collect();
    let app = Router::new().route("/b", get(handler)).route("/b/", get(handler))
        .with_state(Arc::new(Fake { keys, link: Default::default() }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let conf = aws_sdk_s3::Config::builder().behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1")).endpoint_url(url).force_path_style(true)
        .credentials_provider(Credentials::new("test", "test", None, None, "test")).build();
    let t = Target { quick: Client::from_conf(conf.clone()), client: Client::from_conf(conf), bucket: "b".into(), prefix: prefix.into(), recursive, max_requests: 100_000 };
    // The three listings share nothing but the fake link, so give each its turn.
    let (plain, slow) = list(&t, 1, &[]).await.unwrap();
    let mut pages = vec![];
    let (first, fast) = list_with(&t, 16, &[], |p| pages.extend_from_slice(p)).await.unwrap();
    pages.sort();
    assert!(pages == first, "{name}: streamed pages differ");
    let path = std::env::temp_dir().join(format!("s3-speed-test-{}-{name}.list", std::process::id()));
    saved::save(&path, &first).unwrap();
    let disk = saved::load(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let (again, refresh) = list(&t, 16, &disk).await.unwrap();
    // An outdated copy: every third entry gone, and some that no longer exist.
    let mut old: Vec<Entry> = plain.iter().enumerate().filter(|(i, _)| i % 3 != 0).map(|(_, e)| e.clone()).collect();
    old.extend(plain.iter().step_by(7).map(|e| Entry { key: format!("{}~gone", e.key), ..e.clone() }));
    old.sort();
    let (fixed, _) = list(&t, 16, &old).await.unwrap();
    let speedup = slow.total.as_secs_f64() / fast.total.as_secs_f64();
    let line = |s: &s3_speed::Stats| format!("{:>6.2}s {:>4} req {:.2}x data", s.total.as_secs_f64(), s.requests, s.received as f64 / expected.max(1) as f64);
    println!("{name:<20} {expected:>7} entries | {} | {} | refresh {} | {speedup:.1}x", line(&slow), line(&fast), line(&refresh));
    assert_eq!(plain.len() as u64, expected, "{name}: sequential");
    assert!(first == plain, "{name}: parallel differs");
    assert!(disk == plain, "{name}: saved copy differs");
    assert!(again == plain, "{name}: refresh differs");
    assert!(fixed == plain, "{name}: refresh from an outdated copy differs");
    speedup
}

fn mix(i: u64) -> u64 { (i + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(31).wrapping_mul(0xBF58_476D_1CE4_E5B9) }

const N: u64 = 100_000;

macro_rules! shapes {
    ($($test:ident: $keys:expr, $prefix:expr, $recursive:expr, $expected:expr, at least $speedup:expr;)*) => {$(
        #[tokio::test(flavor = "multi_thread")]
        async fn $test() {
            let s = check(stringify!($test), $keys, $prefix, $recursive, $expected).await;
            assert!(s > $speedup, "only {s:.1}x faster");
        }
    )*};
}

fn dated(i: u64) -> String { format!("logs/2026/{:02}/{:02}/{:016x}.gz", i % 12 + 1, i % 28 + 1, mix(i)) }
fn odd(i: u64) -> String { format!("{}/é & <{}> 日本{i}", ["a b", "Ünï", "z", "~", "A-1"][(i % 5) as usize], mix(i) % 97) }

shapes! {
    empty: [], "", true, 0, at least 0.0;
    one_page: (0..1000).map(|i| format!("{i}")), "", true, 1000, at least 0.0;
    flat_numbered: (0..N).map(|i| format!("in/img-{i:08}.jpg")), "in/", false, N, at least 1.5;
    flat_hashes: (0..N).map(|i| format!("{:016x}", mix(i))), "", false, N, at least 1.5;
    dated_logs: (0..N).map(dated), "logs/", true, N, at least 1.5;
    many_folders: (0..N).map(|i| format!("u/user-{:05}/f{}", i / 2, i % 2)), "u/", false, N / 2, at least 1.5;
    odd_names: (0..30_000).map(odd), "", true, 30_000, at least 0.0;
    odd_names_one_folder: (0..30_000).map(odd), "a b/", false, 6_000, at least 0.0;
}

#[test]
fn damaged_saved_listing_is_an_error() {
    let path = std::env::temp_dir().join(format!("s3-speed-test-{}-damaged.list", std::process::id()));
    saved::save(&path, &[Entry { key: "a".into(), size: 1, modified: 2 }]).unwrap();
    let good = std::fs::read(&path).unwrap();
    for bad in [&good[..good.len() - 1], &good[..5], b"", &[&good[..], b"x"].concat()] {
        std::fs::write(&path, bad).unwrap();
        assert!(saved::load(&path).is_err());
    }
    std::fs::remove_file(&path).unwrap();
}
