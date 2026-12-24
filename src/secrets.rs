//! Keeps Cloudflare API tokens in the password store of the system: Credential
//! Manager on Windows, Keychain on macOS, Secret Service on Linux.
//!
//! These calls can wait for the user to unlock the store, so they belong on a
//! background thread.

use anyhow::Result;

use crate::db::d1::ApiToken;

#[cfg(not(any(test, feature = "driver")))]
mod store {
    use anyhow::Result;
    use keyring::{Entry, Error};

    fn entry(account: &str) -> Result<Entry> {
        Ok(Entry::new("Litable: Cloudflare D1", account)?)
    }

    pub fn load(account: &str) -> Result<Option<String>> {
        match entry(account)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn save(account: &str, token: &str) -> Result<()> {
        Ok(entry(account)?.set_password(token)?)
    }

    pub fn delete(account: &str) -> Result<()> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// Automated sessions must not touch the user's passwords, so they keep tokens
/// in memory.
#[cfg(any(test, feature = "driver"))]
mod store {
    use std::collections::BTreeMap;

    use anyhow::Result;
    use keyring as _;

    type Tokens = BTreeMap<String, String>;

    /// Tests run at the same time, each on its own thread.
    #[cfg(test)]
    fn with<R>(work: impl FnOnce(&mut Tokens) -> R) -> R {
        thread_local! {
            static TOKENS: std::cell::RefCell<Tokens> = const {
                std::cell::RefCell::new(BTreeMap::new())
            };
        }
        TOKENS.with_borrow_mut(work)
    }

    #[cfg(not(test))]
    fn with<R>(work: impl FnOnce(&mut Tokens) -> R) -> R {
        static TOKENS: std::sync::Mutex<Tokens> = std::sync::Mutex::new(BTreeMap::new());
        work(&mut TOKENS.lock().unwrap())
    }

    pub fn load(account: &str) -> Result<Option<String>> {
        Ok(with(|tokens| tokens.get(account).cloned()))
    }

    pub fn save(account: &str, token: &str) -> Result<()> {
        with(|tokens| tokens.insert(account.into(), token.into()));
        Ok(())
    }

    pub fn delete(account: &str) -> Result<()> {
        with(|tokens| tokens.remove(account));
        Ok(())
    }
}

/// The token saved for a Cloudflare account, if there is one.
pub fn load(account: &str) -> Result<Option<ApiToken>> {
    Ok(store::load(account)?.map(|token| ApiToken::new(&token)))
}

pub fn save(account: &str, token: &ApiToken) -> Result<()> {
    store::save(account, token.reveal())
}

pub fn delete(account: &str) -> Result<()> {
    store::delete(account)
}
