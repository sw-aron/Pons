//! `pons account`: git accounts, one per repo (see `pons_core::accounts`).
//!
//! The account store is per user (`~/.pons/accounts.toml` plus the
//! keychain), so these run in the caller's process; only assigning an
//! account to a repo goes through [`dispatch`], since it changes the repo's
//! config and the identity the daemon commits with. Nothing here returns a
//! token.

use std::path::Path;

use pons_core::accounts::{
    self, Account, AccountView, LoginPoll, LoginStart, NewAccount, RepoAccount,
};
use serde::{Deserialize, Serialize};

use crate::{Request, decode, dispatch};

/// Every account, which is the default, and whether device-flow sign-in is
/// set up (an OAuth client id is configured).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountList {
    pub accounts: Vec<AccountView>,
    #[serde(default)]
    pub default: Option<String>,
    pub device_flow: bool,
}

pub fn account_list() -> Result<AccountList, String> {
    let accounts = accounts::list()?;
    Ok(AccountList {
        default: accounts
            .iter()
            .find(|a| a.default)
            .map(|a| a.account.id.clone()),
        accounts,
        device_flow: accounts::client_id().is_some(),
    })
}

/// What `pons account add` takes. With a token, login, name and email come
/// from GitHub unless given; without one, `id`, `name` and `email` are
/// required (an SSH-only or identity-only account).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountAdd {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub ssh_key: Option<String>,
}

impl AccountAdd {
    fn into_account(self) -> Account {
        Account {
            id: self.id.unwrap_or_default(),
            label: self.label,
            name: self.name.unwrap_or_default(),
            email: self.email.unwrap_or_default(),
            login: self.login,
            host: self
                .host
                .unwrap_or_else(|| accounts::DEFAULT_HOST.to_owned()),
            ssh_key: self.ssh_key,
            has_token: false,
            created_at: 0,
        }
    }

    fn new_account(&self) -> NewAccount {
        NewAccount {
            id: self.id.clone(),
            label: self.label.clone(),
            host: self.host.clone(),
            ssh_key: self.ssh_key.clone(),
            name: self.name.clone(),
            email: self.email.clone(),
        }
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

/// Add (or update) an account, storing `token` in the keychain.
pub async fn account_add(add: AccountAdd, token: Option<String>) -> Result<Account, String> {
    let token = token.filter(|t| !t.trim().is_empty());
    blocking(move || match token {
        // Everything given: no need to ask GitHub who the token is.
        Some(token)
            if add.id.is_some()
                && add.login.is_some()
                && add.name.is_some()
                && add.email.is_some() =>
        {
            accounts::add(add.into_account(), Some(token.trim()))
        }
        Some(token) => accounts::add_with_token(accounts::http(), token.trim(), &add.new_account()),
        None => {
            if add.id.is_none() {
                return Err("an account without a token needs an id (or pass a token)".into());
            }
            if add.name.is_none() || add.email.is_none() {
                return Err("an account without a token needs --name and --email".into());
            }
            accounts::add(add.into_account(), None)
        }
    })
    .await
}

/// Copy a `gh` login (`gh auth token --user <user>`) into a Pons account.
pub async fn account_import_gh(user: Option<String>, add: AccountAdd) -> Result<Account, String> {
    blocking(move || accounts::import_gh(accounts::http(), user.as_deref(), add.new_account()))
        .await
}

/// GitHub logins `gh` has on `host` (default github.com).
pub async fn account_gh_logins(host: Option<String>) -> Result<Vec<String>, String> {
    blocking(move || accounts::gh_logins(host.as_deref())).await
}

/// Start device-flow sign-in: show `user_code` and `verification_uri`,
/// then call [`account_login_poll`] every `interval` seconds.
pub async fn account_login_start(
    client_id: Option<String>,
    add: AccountAdd,
) -> Result<LoginStart, String> {
    blocking(move || {
        accounts::login_start(accounts::http(), client_id.as_deref(), add.new_account())
    })
    .await
}

pub async fn account_login_poll(login_id: String) -> Result<LoginPoll, String> {
    blocking(move || accounts::login_poll(accounts::http(), &login_id)).await
}

pub fn account_remove(id: &str) -> Result<bool, String> {
    accounts::remove(id)
}

/// Set the default account (`None`: no default; unassigned repos use the
/// global git setup).
pub fn account_default(id: Option<&str>) -> Result<Option<String>, String> {
    accounts::set_default(id)
}

/// Remember the GitHub OAuth app client id device-flow sign-in uses.
pub fn account_set_client_id(client_id: Option<&str>) -> Result<(), String> {
    accounts::set_client_id(client_id)
}

/// Which account the repo at `repo` uses.
pub async fn account_show(repo: &Path) -> Result<RepoAccount, String> {
    decode(
        dispatch(
            repo,
            Request::Account {
                set: None,
                clear: false,
            },
        )
        .await?,
    )
}

/// Assign `account` to the repo (`system`: global git setup; `None`: the
/// default account).
pub async fn account_use(repo: &Path, account: Option<String>) -> Result<RepoAccount, String> {
    let clear = account.is_none();
    decode(
        dispatch(
            repo,
            Request::Account {
                set: account,
                clear,
            },
        )
        .await?,
    )
}
