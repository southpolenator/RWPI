//! The `cargo msix` build target. Keep packaging out of the app's build script
//! so it can use both finished executables from the same Cargo invocation.

use std::env;
use std::path::Path;
use std::process::Command;

use anyhow::{ensure, Context, Result};

const TARGET: &str = "x86_64-pc-windows-msvc";

fn main() -> Result<()> {
    ensure!(
        cfg!(windows),
        "cargo msix requires Windows and the Windows SDK"
    );
    let mut args = env::args_os().skip(1);
    let store = match args.next() {
        None => false,
        Some(flag) if flag == "--store" && args.next().is_none() => true,
        _ => anyhow::bail!("usage: cargo msix [--store]"),
    };
    // Partner Center reserves the fourth field for the Store.
    let revision = if store {
        0
    } else {
        match env::var("RWPI_BUILD_NUMBER") {
            Ok(number) => number.parse::<u16>().context("invalid RWPI_BUILD_NUMBER")?,
            Err(env::VarError::NotPresent) => 0,
            Err(e) => return Err(e.into()),
        }
    };
    let version = package_version(env!("CARGO_PKG_VERSION"), revision)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target_dir = env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());

    // The optional service is copied outside the package. Link the runtime
    // into both binaries so neither needs a separately installed VC++ runtime.
    let build = Command::new(env!("CARGO"))
        .current_dir(&root)
        .args(["build", "--release", "--locked", "--target", TARGET])
        .arg("--target-dir")
        .arg(&target_dir)
        .args(["-p", "rwpi-app", "-p", "rwpi-service"])
        .env("RWPI_BUILD_NUMBER", revision.to_string())
        .env("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-feature=+crt-static")
        .status()
        .context("starting Cargo")?;
    ensure!(build.success(), "release build failed");

    let pack = Command::new("powershell.exe")
        .current_dir(root)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-File",
            "tools/msix/pack.ps1",
        ])
        .arg(version)
        .arg(Path::new(&target_dir).join(TARGET).join("release"))
        .arg(Path::new(&target_dir).join("msix"))
        .args(store.then_some("-Store"))
        .status()
        .context("starting Windows PowerShell")?;
    ensure!(pack.success(), "MSIX packaging failed");
    Ok(())
}

// Match the executables' numeric file version.
fn package_version(version: &str, revision: u16) -> Result<String> {
    let fields: Vec<_> = version.split('.').collect();
    ensure!(
        fields.len() == 3
            && fields.iter().all(|field| field.parse::<u16>().is_ok())
            && fields[0] != "0",
        "expected major.minor.patch with a nonzero major and each field at most 65535, got {version}"
    );
    Ok(format!("{version}.{revision}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_numeric_file_version() {
        assert_eq!(package_version("1.0.1", 0).unwrap(), "1.0.1.0");
        assert_eq!(package_version("1.0.1", 42).unwrap(), "1.0.1.42");
        assert_eq!(
            package_version("2.3.65535", 65535).unwrap(),
            "2.3.65535.65535"
        );
    }

    #[test]
    fn rejects_overflow_and_ambiguous_versions() {
        for version in ["0.1.0", "1.65536.0", "1.2", "1.2.3-rc.1", "1.2.3+build"] {
            assert!(package_version(version, 0).is_err());
        }
    }
}
