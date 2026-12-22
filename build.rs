//! Gives the Windows program its icon and version details.
use std::path::Path;

fn main() -> Result<(), String> {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }
    use rune_update::win_install::resources::{Resources, embed};
    let name = "Fast S3 Browser";
    embed(&Resources::new(Path::new("assets/logo.ico"), Path::new("assets/app.manifest"), "s3-browser.exe", env!("CARGO_PKG_VERSION")).names(name, name, name))
}
