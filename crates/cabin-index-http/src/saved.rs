//! The documents of an HTTP index as the last online run read them,
//! kept below the user's cache for a run that may not use the network.
//!
//! Only such a run reads them; an online run always asks the registry.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::client::MAX_BODY_BYTES;
use crate::error::IndexHttpError;

/// What is saved for a package document the registry answered with a
/// `404`.  It names no package, so it cannot be a document.
pub(crate) const NOT_FOUND: &[u8] = b"{\"not-found\":true}\n";

/// The saved documents of one index, laid out as a registry below
/// `<cache>/index/<key>/`.  The key is the SHA-256 of the index URL, so
/// no index can stand in for another, and the URL is not on disk.
#[derive(Debug, Clone)]
pub(crate) struct SavedIndex {
    cache: PathBuf,
    dir: PathBuf,
    url: String,
    failure: OnceLock<String>,
}

impl SavedIndex {
    /// The documents of the index at the normalized `base` URL.
    pub(crate) fn new(cache: &Path, base: &url::Url) -> Self {
        let key = cabin_core::Checksum::of_bytes(base.as_str().as_bytes());
        Self {
            cache: cache.to_path_buf(),
            dir: cache.join("index").join(key.hex()),
            url: base.to_string(),
            failure: OnceLock::new(),
        }
    }

    /// The document at `relative`, which an error calls `label`.
    ///
    /// # Errors
    /// [`IndexHttpError::NotSaved`] when no online run read it,
    /// [`IndexHttpError::PackageNotFound`] when the last one was told
    /// that there is none, and [`IndexHttpError::UnusableSave`] when the
    /// file cannot be read.
    ///
    /// Outside Verus: which one it is rests on what the file system
    /// answers.
    pub(crate) fn read(&self, relative: &str, label: &str) -> Result<Vec<u8>, IndexHttpError> {
        match self.read_file(relative) {
            Ok(body) if body == NOT_FOUND => Err(IndexHttpError::PackageNotFound {
                name: label.to_owned(),
            }),
            Ok(body) => Ok(body),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Err(IndexHttpError::NotSaved {
                url: self.url.clone(),
                document: relative.to_owned(),
            }),
            Err(err) => Err(self.unusable(relative, &err)),
        }
    }

    pub(crate) fn unusable(
        &self,
        relative: &str,
        reason: &dyn std::fmt::Display,
    ) -> IndexHttpError {
        IndexHttpError::UnusableSave {
            path: self.dir.join(relative),
            message: reason.to_string(),
        }
    }

    /// Save `body` as the document at `relative`.  The run has what it
    /// asked for already, so a cache that cannot be written, such as a
    /// read-only one, does not fail it.
    pub(crate) fn save(&self, relative: &str, body: &[u8]) {
        if let Err(err) = self.write_file(relative, body) {
            let path = self.dir.join(relative);
            let _ = self.failure.set(format!("{}: {err}", path.display()));
        }
    }

    /// Why the first document that could not be saved was not.
    pub(crate) fn failure(&self) -> Option<&str> {
        self.failure.get().map(String::as_str)
    }

    fn write_file(&self, relative: &str, body: &[u8]) -> io::Result<()> {
        if self.read_file(relative).is_ok_and(|saved| saved == body) {
            return Ok(());
        }
        let path = self.path(relative)?;
        fs::create_dir_all(path.parent().expect("the path is below the cache"))?;
        cabin_fs::write_atomic(&path, body)
    }

    /// A project may carry its own cache, so neither a link, nor a file
    /// that never ends, nor a pipe may stand at the path.
    fn read_file(&self, relative: &str) -> io::Result<Vec<u8>> {
        let path = self.path(relative)?;
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(io::Error::other("it is not a regular file; remove it"));
        }
        let mut body = Vec::new();
        File::open(&path)?
            .take(MAX_BODY_BYTES as u64 + 1)
            .read_to_end(&mut body)?;
        if body.len() > MAX_BODY_BYTES {
            return Err(io::Error::other("it is larger than a package document"));
        }
        Ok(body)
    }

    fn path(&self, relative: &str) -> io::Result<PathBuf> {
        let path = self.dir.join(relative);
        match cabin_fs::first_symlink_below(&self.cache, &path)? {
            Some(link) => Err(io::Error::other(format!(
                "remove the symbolic link {}",
                link.display()
            ))),
            None => Ok(path),
        }
    }
}
