use std::{io::Write, path::Path, process::Command};

use shadow_rs::ShadowBuilder;

fn main() -> shadow_rs::SdResult<()> {
    println!("cargo:rerun-if-changed=build.rs");
    let checkout = Path::new(".git").exists();
    if checkout
        && let Ok(output) = Command::new("git")
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "HEAD",
                "--git-path",
                "refs/heads",
                "--git-path",
                "packed-refs",
            ])
            .output()
        && output.status.success()
    {
        for path in String::from_utf8_lossy(&output.stdout).lines() {
            if Path::new(path).exists() {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }

    // Git can find a parent repository when building from a source archive.
    ShadowBuilder::builder().build()?.hook(|mut file| {
        writeln!(
            file,
            "pub const TUI_SHORT_COMMIT: &str = if {checkout} {{ SHORT_COMMIT }} else {{ \"\" }};"
        )?;
        Ok(())
    })
}
