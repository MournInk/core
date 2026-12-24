//! Persistent account storage.
//!
//! Accounts are stored as a single JSON document inside the launcher data
//! directory. On Unix the file is created with mode `0600` before any token is
//! written, so tokens are never world-readable even for a moment.

use crate::auth::Account;
use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// On-disk account list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountsFile {
    /// Currently selected account name (or uuid).
    #[serde(default)]
    pub selected: Option<String>,
    /// All stored accounts.
    #[serde(default)]
    pub accounts: Vec<Account>,
}

/// Repository for stored accounts.
pub struct AccountStore {
    path: PathBuf,
    data: AccountsFile,
}

impl AccountStore {
    /// Load (or create) the store at `path`.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => AccountsFile::default(),
            Err(e) => return Err(crate::Error::io(&path, e)),
        };
        Ok(Self { path, data })
    }

    /// All accounts.
    pub fn accounts(&self) -> &[Account] {
        &self.data.accounts
    }

    /// Selected account, if any.
    pub fn selected(&self) -> Option<&Account> {
        self.data
            .selected
            .as_ref()
            .and_then(|sel| {
                self.data
                    .accounts
                    .iter()
                    .find(|a| &a.uuid == sel || &a.name == sel)
            })
            .or_else(|| self.data.accounts.first())
    }

    /// Add or replace an account (matched by uuid) and persist.
    pub fn upsert(&mut self, account: Account) -> Result<()> {
        if let Some(existing) = self
            .data
            .accounts
            .iter_mut()
            .find(|a| a.uuid == account.uuid)
        {
            *existing = account;
        } else {
            self.data.accounts.push(account);
        }
        self.save()
    }

    /// Select an account by uuid.
    pub fn select(&mut self, uuid: &str) -> Result<()> {
        self.data.selected = Some(uuid.to_string());
        self.save()
    }

    /// Remove an account by uuid.
    pub fn remove(&mut self, uuid: &str) -> Result<()> {
        self.data.accounts.retain(|a| a.uuid != uuid);
        if self.data.selected.as_deref() == Some(uuid) {
            self.data.selected = None;
        }
        self.save()
    }

    /// Persist the store.
    pub fn save(&self) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.data)?;
        write_private(&self.path, &json)
    }
}

/// Write a file with `0600` permissions.
fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use crate::error::IoContext;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        crate::util::fs::ensure_parent(path)?;
        let tmp = crate::util::fs::temp_path_for(path);
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .with_path(&tmp)?;
            f.write_all(data).with_path(&tmp)?;
        }
        std::fs::rename(&tmp, path).with_path(path)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        crate::util::fs::atomic_write(path, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_store_is_reported_without_overwriting_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        let original = b"{invalid account data";
        std::fs::write(&path, original).unwrap();

        assert!(AccountStore::open(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        {
            let mut store = AccountStore::open(&path).unwrap();
            store.upsert(Account::offline("Steve")).unwrap();
            store.select(&Account::offline("Steve").uuid).unwrap();
        }
        let store = AccountStore::open(&path).unwrap();
        assert_eq!(store.accounts().len(), 1);
        assert_eq!(store.selected().unwrap().name, "Steve");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
