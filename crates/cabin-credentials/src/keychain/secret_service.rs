//! Secret Service entries (GNOME Keyring, `KWallet`, `KeePassXC`).

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use secret_service::EncryptionType;
use secret_service::blocking::{Item, SecretService};
use zbus::connection::Builder;
use zruntime::SharedRuntime;

use crate::{CredentialsError, KEYCHAIN_SERVICE, keychain_unavailable};

/// Limit for connecting to the bus and for each call, so that a bus or
/// service that stopped answering degrades to the file instead of
/// blocking the command.  Waiting for the user to answer an unlock
/// prompt is not a call and has no limit.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Lookup attributes, which also match the entries that earlier Cabin
/// versions stored through the `keyring` crate.
fn attributes(origin: &str) -> HashMap<&str, &str> {
    HashMap::from([("service", KEYCHAIN_SERVICE), ("username", origin)])
}

fn connect<'a>(bus: Builder<'_>) -> Result<SecretService<'a>, CredentialsError> {
    // `method_timeout` starts to apply once the connection is built.
    let connection = zbus::block_on(async {
        let build = bus.method_timeout(TIMEOUT).build();
        SharedRuntime::current()?
            .timeout(TIMEOUT, build)
            .await
            .map_err(io::Error::from)?
    })
    .map_err(|err| keychain_unavailable(&err))?;
    SecretService::connect_with_existing(EncryptionType::Plain, connection)
        .map_err(|err| keychain_unavailable(&err))
}

/// The entry for `origin`, unlocked, if there is one.
fn find<'a>(
    service: &'a SecretService<'a>,
    origin: &str,
) -> Result<Option<Item<'a>>, CredentialsError> {
    let found = service
        .search_items(attributes(origin))
        .map_err(|err| keychain_unavailable(&err))?;
    if found.unlocked.len() + found.locked.len() > 1 {
        return Err(keychain_unavailable(&format!(
            "more than one entry for {origin}"
        )));
    }
    if let Some(item) = found.locked.first() {
        item.unlock().map_err(|err| keychain_unavailable(&err))?;
    }
    Ok(found.unlocked.into_iter().chain(found.locked).next())
}

/// Read the entry for `origin`, if there is one.
pub(crate) fn get(origin: &str) -> Result<Option<String>, CredentialsError> {
    let service = connect(Builder::session())?;
    let Some(item) = find(&service, origin)? else {
        return Ok(None);
    };
    let secret = item
        .get_secret()
        .map_err(|err| keychain_unavailable(&err))?;
    String::from_utf8(secret)
        .map(Some)
        .map_err(|err| keychain_unavailable(&err))
}

/// Store `value` for `origin`, replacing any previous entry.
pub(crate) fn set(origin: &str, value: &str) -> Result<(), CredentialsError> {
    let service = connect(Builder::session())?;
    if let Some(item) = find(&service, origin)? {
        return item
            .set_secret(value.as_bytes(), "text/plain")
            .map_err(|err| keychain_unavailable(&err));
    }
    create(&service, origin, value).map_err(|err| keychain_unavailable(&err))
}

fn create(
    service: &SecretService<'_>,
    origin: &str,
    value: &str,
) -> Result<(), secret_service::Error> {
    let collection = service.get_default_collection()?;
    if collection.is_locked()? {
        collection.unlock()?;
    }
    let label = format!("Cabin registry session for {origin}");
    collection.create_item(
        &label,
        attributes(origin),
        value.as_bytes(),
        true,
        "text/plain",
    )?;
    Ok(())
}

/// Remove the entry for `origin`.  Returns whether one existed.
pub(crate) fn delete(origin: &str) -> Result<bool, CredentialsError> {
    let service = connect(Builder::session())?;
    let Some(item) = find(&service, origin)? else {
        return Ok(false);
    };
    item.delete().map_err(|err| keychain_unavailable(&err))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    #[test]
    fn a_bus_that_never_answers_is_unavailable() {
        let dir = assert_fs::TempDir::new().unwrap();
        let socket = dir.path().join("bus");
        let _listener = UnixListener::bind(&socket).unwrap();
        let address = format!("unix:path={}", socket.display());

        let result = connect(Builder::address(address.as_str()));

        assert!(matches!(
            result,
            Err(CredentialsError::KeychainUnavailable { .. })
        ));
    }
}
