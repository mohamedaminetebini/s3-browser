# <img src="assets/logo.svg" width="32" alt=""> Fast S3 Browser

A small, fast desktop app for browsing S3 buckets, for Windows and Linux. Written in Rust.

![A bucket with a text file open](assets/screenshot.png)

- Lists big folders quickly by asking S3 for many parts at once
- Shows all your buckets, or opens just one by name
- Works with AWS, public buckets and S3-compatible services (set the endpoint)
- Opens text files, unpacks gzip and formats JSON and XML
- Downloads one file, several, or whole folders, and carries on after a broken connection
- Only reads from S3: it can't change or delete your files

## Install

Get the latest version from [Releases](../../releases/latest).

- **Windows:** run the `-setup.exe`. It isn't signed, so Windows may warn about an unknown publisher: choose *More info*, then *Run anyway*.
- **Ubuntu, Debian, Mint:** `sudo apt install ./s3-browser_*_amd64.deb`
- **Other Linux:** unpack the `.tar.gz` and run `usr/bin/s3-browser` inside it.

## Your keys

If you choose *Remember on this computer*, the last sign-in is kept in Windows Credential Manager or your Linux keyring. Otherwise your keys are gone when you close the app.

## Build

Needs [Rust](https://rustup.rs). On Linux, also `libxkbcommon-dev` and `libwayland-dev`.

```sh
cargo run --release
cargo test --workspace
```

The app is in `src`, and the part that lists and downloads from S3 is in `engine`.

To publish a version, change `version` in `Cargo.toml`, commit, and push a matching tag such as `v0.1.0`.
