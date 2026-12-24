//! macOS Keychain and Windows Credential Manager entries.

use keyring::{Entry, Error};

use crate::{CredentialsError, KEYCHAIN_SERVICE, keychain_unavailable};

fn entry(origin: &str) -> Result<Entry, CredentialsError> {
    Entry::new(KEYCHAIN_SERVICE, origin).map_err(|err| keychain_unavailable(&err))
}

/// Read the entry for `origin`, if there is one.
pub(crate) fn get(origin: &str) -> Result<Option<String>, CredentialsError> {
    match entry(origin)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(Error::NoEntry) => Ok(None),
        Err(err) => Err(keychain_unavailable(&err)),
    }
}

/// Store `value` for `origin`, replacing any previous entry.
pub(crate) fn set(origin: &str, value: &str) -> Result<(), CredentialsError> {
    entry(origin)?
        .set_password(value)
        .map_err(|err| keychain_unavailable(&err))
}

/// Remove the entry for `origin`.  Returns whether one existed.
pub(crate) fn delete(origin: &str) -> Result<bool, CredentialsError> {
    match entry(origin)?.delete_credential() {
        Ok(()) => Ok(true),
        Err(Error::NoEntry) => Ok(false),
        Err(err) => Err(keychain_unavailable(&err)),
    }
}
