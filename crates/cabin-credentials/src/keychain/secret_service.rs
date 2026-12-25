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
#[expect(
    clippy::needless_pass_by_value,
    clippy::unused_self,
    clippy::used_underscore_binding,
    reason = "the D-Bus interfaces decide the signatures"
)]
mod tests {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use zbus::object_server::SignalEmitter;
    use zbus::{Connection, Guid, OwnedObjectPath, OwnedVariant, Variant};

    use super::*;

    const ORIGIN: &str = "https://registry.example.com";
    const TOKEN: &str = "cabin_ses_not-a-real-token";
    const SERVICE: &str = "/org/freedesktop/secrets";
    const COLLECTION: &str = "/org/freedesktop/secrets/collection/login";
    const ITEM: &str = "/org/freedesktop/secrets/collection/login/1";
    const PROMPT: &str = "/org/freedesktop/secrets/prompt/1";
    const NONE: &str = "/";

    /// The Secret Service of a desktop with one entry at most, and what
    /// its user does when asked to unlock it.
    #[derive(Clone)]
    struct Keyring {
        locked: Arc<Mutex<bool>>,
        secret: Arc<Mutex<Option<Vec<u8>>>>,
        dismisses: bool,
        answers_after: Duration,
    }

    type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

    fn path(path: &str) -> OwnedObjectPath {
        path.try_into().unwrap()
    }

    impl Keyring {
        /// One whose user unlocks it at once.
        fn locked(secret: Option<&str>) -> Self {
            Self {
                locked: Arc::new(Mutex::new(true)),
                secret: Arc::new(Mutex::new(secret.map(|secret| secret.as_bytes().to_vec()))),
                dismisses: false,
                answers_after: Duration::ZERO,
            }
        }

        fn is_locked(&self) -> bool {
            *self.locked.lock().unwrap()
        }

        fn secret(&self) -> Option<Vec<u8>> {
            self.secret.lock().unwrap().clone()
        }

        /// The service end of a connection, and a client of it.
        fn serve(&self) -> (Connection, SecretService<'static>) {
            let (desktop, client) = UnixStream::pair().unwrap();
            let served = Builder::unix_stream(desktop)
                .server(Guid::generate())
                .p2p()
                .serve_at(SERVICE, Service(self.clone()))
                .serve_at(COLLECTION, Collection(self.clone()))
                .serve_at(ITEM, Entry(self.clone()))
                .serve_at(PROMPT, Prompt(self.clone()));
            let serving = thread::spawn(|| zbus::block_on(served.build()).unwrap());
            let service = connect(Builder::unix_stream(client).p2p()).unwrap();
            (serving.join().unwrap(), service)
        }
    }

    struct Service(Keyring);

    #[zbus::interface(name = "org.freedesktop.Secret.Service")]
    impl Service {
        fn open_session(
            &self,
            _algorithm: &str,
            _input: Variant<'_>,
        ) -> (OwnedVariant, OwnedObjectPath) {
            (
                Variant::from("").try_into().unwrap(),
                path("/org/freedesktop/secrets/session/1"),
            )
        }

        fn search_items(
            &self,
            _attributes: HashMap<String, String>,
        ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
            let found = self.0.secret().map(|_| path(ITEM)).into_iter().collect();
            if self.0.is_locked() {
                (vec![], found)
            } else {
                (found, vec![])
            }
        }

        fn unlock(
            &self,
            _objects: Vec<OwnedObjectPath>,
        ) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
            (vec![], path(PROMPT))
        }

        fn read_alias(&self, _name: &str) -> OwnedObjectPath {
            path(COLLECTION)
        }
    }

    struct Prompt(Keyring);

    #[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
    impl Prompt {
        fn prompt(&self, _window_id: &str, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            let (keyring, emitter) = (self.0.clone(), emitter.to_owned());
            thread::spawn(move || {
                thread::sleep(keyring.answers_after);
                *keyring.locked.lock().unwrap() = keyring.dismisses;
                zbus::block_on(Self::completed(
                    &emitter,
                    keyring.dismisses,
                    Variant::from(""),
                ))
                .unwrap();
            });
        }

        #[zbus(signal)]
        async fn completed(
            emitter: &SignalEmitter<'_>,
            dismissed: bool,
            result: Variant<'_>,
        ) -> zbus::Result<()>;
    }

    struct Collection(Keyring);

    #[zbus::interface(name = "org.freedesktop.Secret.Collection")]
    impl Collection {
        #[zbus(property)]
        fn locked(&self) -> bool {
            self.0.is_locked()
        }

        fn create_item(
            &self,
            _properties: HashMap<String, OwnedVariant>,
            secret: Secret,
            _replace: bool,
        ) -> (OwnedObjectPath, OwnedObjectPath) {
            *self.0.secret.lock().unwrap() = Some(secret.2);
            (path(ITEM), path(NONE))
        }
    }

    struct Entry(Keyring);

    #[zbus::interface(name = "org.freedesktop.Secret.Item")]
    impl Entry {
        fn get_secret(&self, session: OwnedObjectPath) -> (Secret,) {
            let value = self.0.secret().unwrap();
            ((session, vec![], value, "text/plain".to_owned()),)
        }
    }

    #[test]
    fn the_user_may_take_longer_to_unlock_an_entry_than_a_call() {
        let keyring = Keyring {
            answers_after: TIMEOUT * 2,
            ..Keyring::locked(Some(TOKEN))
        };
        let (_serving, service) = keyring.serve();

        let item = find(&service, ORIGIN).unwrap().unwrap();

        assert!(!keyring.is_locked());
        assert!(item.get_secret().unwrap() == TOKEN.as_bytes());
    }

    #[test]
    fn an_entry_the_user_does_not_unlock_is_unavailable_and_not_missing() {
        let keyring = Keyring {
            dismisses: true,
            ..Keyring::locked(Some(TOKEN))
        };
        let (_serving, service) = keyring.serve();

        let found = find(&service, ORIGIN).map(|item| item.is_some());

        assert!(matches!(
            found,
            Err(CredentialsError::KeychainUnavailable { .. })
        ));
    }

    #[test]
    fn storing_unlocks_the_collection_however_long_the_user_takes() {
        let keyring = Keyring {
            answers_after: TIMEOUT * 2,
            ..Keyring::locked(None)
        };
        let (_serving, service) = keyring.serve();

        create(&service, ORIGIN, TOKEN).unwrap();

        assert!(!keyring.is_locked());
        assert!(keyring.secret().unwrap() == TOKEN.as_bytes());
    }

    #[test]
    fn storing_fails_when_the_user_does_not_unlock_the_collection() {
        let keyring = Keyring {
            dismisses: true,
            ..Keyring::locked(None)
        };
        let (_serving, service) = keyring.serve();

        let stored = create(&service, ORIGIN, TOKEN);

        assert!(matches!(stored, Err(secret_service::Error::Prompt)));
        assert!(keyring.secret().is_none());
    }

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
