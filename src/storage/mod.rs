use std::{
    env, fs,
    fs::{DirBuilder, File, OpenOptions},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

pub fn data_home_directory() -> Result<PathBuf> {
    let data_home = match env::var_os("XDG_DATA_HOME") {
        Some(path) => PathBuf::from(path),
        None => {
            PathBuf::from(env::var_os("HOME").context("Neither XDG_DATA_HOME nor HOME is set")?)
                .join(".local")
                .join("share")
        }
    };
    if !data_home.is_absolute() {
        bail!("XDG_DATA_HOME must be an absolute path");
    }
    Ok(data_home)
}

pub fn ensure_private_directory(path: &Path, purpose: &str) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Could not create private {purpose} directory"));
        }
    }

    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("Could not inspect {purpose} directory"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("{purpose} path must be a real directory, not a symlink or file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("{purpose} directory has permissions broader than 0700");
        }
    }
    Ok(())
}

pub fn create_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
