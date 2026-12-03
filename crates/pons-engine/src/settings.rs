//! jj-lib needs `UserSettings` for everything (author, op metadata, defaults).
//! Pons builds them from jj's defaults plus the user's git identity.

use std::process::Command;

use jj_lib::config::{ConfigLayer, ConfigSource, StackedConfig};
use jj_lib::settings::UserSettings;

use crate::error::{Context, Result};

/// Settings for the repo whose config assigns `account` (see
/// `pons_core::accounts`): its git account's name and email, else the
/// default account's, else the user's git identity.
pub(crate) fn user_settings_for(account: Option<&str>) -> Result<UserSettings> {
    let identity = pons_core::accounts::resolve(account)
        .ok()
        .and_then(|r| r.account)
        .map(|a| (a.name, a.email));
    user_settings_as(identity)
}

fn user_settings_as(identity: Option<(String, String)>) -> Result<UserSettings> {
    let (name, email) = identity.unwrap_or_else(|| {
        (
            git_config("user.name").unwrap_or_else(|| "Pons".to_owned()),
            git_config("user.email").unwrap_or_else(|| "pons@localhost".to_owned()),
        )
    });
    let hostname = Command::new("hostname")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default();
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();

    let mut user = toml::Table::new();
    user.insert("name".into(), name.into());
    user.insert("email".into(), email.into());
    let mut operation = toml::Table::new();
    operation.insert("hostname".into(), hostname.into());
    operation.insert("username".into(), username.into());
    // Pons records provenance itself; synthetic predecessors would only add noise.
    let mut git = toml::Table::new();
    git.insert("record-synthetic-predecessors".into(), false.into());
    // Git-style conflict markers (<<<<<<< ======= >>>>>>>) are what editors,
    // merge tools and agents understand.
    let mut ui = toml::Table::new();
    ui.insert("conflict-marker-style".into(), "git".into());
    let mut root = toml::Table::new();
    root.insert("ui".into(), ui.into());
    root.insert("user".into(), user.into());
    root.insert("operation".into(), operation.into());
    root.insert("git".into(), git.into());

    let mut config = StackedConfig::with_defaults();
    let layer =
        ConfigLayer::parse(ConfigSource::User, &root.to_string()).ctx("building jj config")?;
    config.add_layer(layer);
    let home = std::env::var_os("HOME").map(Into::into);
    UserSettings::from_config_and_home_dir(config, home).ctx("loading jj settings")
}

fn git_config(key: &str) -> Option<String> {
    let out = Command::new("git")
        .args(["config", "--get", key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!value.is_empty()).then_some(value)
}
