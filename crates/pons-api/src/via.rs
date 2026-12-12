//! Which client sent a request (L138): the desktop app, a phone, `pons` in a
//! terminal, an MCP server, or another remote-access token.
//!
//! A person's decisions are answered, dismissed and marked from several
//! places, and the record has to say which. ponsd works out what it can
//! itself, and only takes the client's word for the rest:
//!
//! - **Over remote access** (`/v1/rpc`), the device token says it all: a
//!   phone paired with "Pair a phone", another of the owner's machines
//!   (a peer), or another token, with the token's device name and id. What
//!   the client claims is kept only as [`Via::said`].
//! - **On this computer**, every client reaches ponsd over the same owner-only
//!   socket, so the client names itself (`desktop`, `cli`, `mcp`), and ponsd
//!   adds the process on the other end of the socket as the OS reports it
//!   ([`Via::pid`], [`Via::program`]). That can't be faked by what's sent,
//!   but a program of the same user can still claim to be the desktop (see
//!   SPEC › Decisions, and L130).
//! - Run in-process (no ponsd), the process is the client itself.

use serde::{Deserialize, Serialize};

/// What kind of client sent a request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// The Pons desktop app on this computer.
    Desktop,
    /// A phone, over remote access (its token was made by "Pair a phone").
    Phone,
    /// `pons` in a terminal on this computer.
    Cli,
    /// A `pons mcp` server on this computer.
    Mcp,
    /// Another remote-access token.
    Remote,
    /// Another of the owner's machines (L117): its app or its General.
    Peer,
    /// Something on this computer that didn't say what it is.
    Local,
}

impl ClientKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Phone => "phone",
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::Remote => "remote",
            Self::Peer => "peer",
            Self::Local => "local",
        }
    }

    /// Only ponsd's remote handler gives these, from the caller's token.
    pub fn is_remote(self) -> bool {
        matches!(self, Self::Phone | Self::Remote | Self::Peer)
    }
}

/// Which client sent a request, as recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Via {
    pub client: ClientKind,
    /// ponsd worked `client` out itself (from a remote token), rather than
    /// taking the client's word for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked: bool,
    /// What the client said it was, when that isn't `client`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<ClientKind>,
    /// Over remote access: the token's device name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Over remote access: the token's id (`pons remote token list`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// On this computer: the process that connected to ponsd, as the OS
    /// reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// That process's program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

impl Via {
    /// What a client says about itself; ponsd fills in the rest.
    pub fn said(client: ClientKind) -> Self {
        Self {
            client,
            checked: false,
            said: None,
            device: None,
            token: None,
            pid: None,
            program: None,
        }
    }

    /// A request that came over this computer's socket (or ran in-process)
    /// from process `pid`: the client's own word for what it is, plus what
    /// the OS says. A claim to be a remote client (a phone, a token, a peer)
    /// is only ponsd's to make, so it becomes [`ClientKind::Local`].
    pub fn local(claim: Option<&Via>, pid: Option<u32>) -> Self {
        let said = claim.map(|v| v.client);
        let client = said.filter(|c| !c.is_remote()).unwrap_or(ClientKind::Local);
        Self {
            client,
            checked: false,
            said: said.filter(|s| *s != client),
            device: None,
            token: None,
            pid,
            program: pid
                .and_then(pons_platform::process::exe_of)
                .map(|p| p.to_string_lossy().into_owned()),
        }
    }

    /// One line for people: `phone "Aron's iPhone" (token 1a2b)`,
    /// `desktop (its word; /Applications/Pons.app/..., pid 42)`.
    pub fn describe(&self) -> String {
        let mut out = self.client.as_str().to_owned();
        if let Some(device) = &self.device {
            out.push_str(&format!(" {device:?}"));
        }
        let mut notes = Vec::new();
        if let Some(token) = &self.token {
            notes.push(format!("token {token}"));
        }
        if let Some(said) = self.said {
            notes.push(format!("said {}", said.as_str()));
        }
        if !self.checked && !self.client.is_remote() && self.client != ClientKind::Local {
            notes.push("its word".to_owned());
        }
        match (&self.program, self.pid) {
            (Some(program), Some(pid)) => notes.push(format!("{program}, pid {pid}")),
            (None, Some(pid)) => notes.push(format!("pid {pid}")),
            (Some(program), None) => notes.push(program.clone()),
            (None, None) => {}
        }
        if !notes.is_empty() {
            out.push_str(&format!(" ({})", notes.join("; ")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_clients_cannot_claim_to_be_remote() {
        let me = std::process::id();
        for remote in [ClientKind::Phone, ClientKind::Remote, ClientKind::Peer] {
            let via = Via::local(Some(&Via::said(remote)), Some(me));
            assert_eq!(via.client, ClientKind::Local);
            assert_eq!(via.said, Some(remote));
        }
        let via = Via::local(Some(&Via::said(ClientKind::Desktop)), Some(me));
        assert_eq!(
            (via.client, via.said, via.pid),
            (ClientKind::Desktop, None, Some(me))
        );
        assert!(via.program.is_some(), "the OS says which program");
        assert!(!via.checked);
        assert_eq!(Via::local(None, None).client, ClientKind::Local);
    }

    #[test]
    fn local_provenance_discards_supplied_metadata_even_without_peer_credentials() {
        let claim = Via {
            client: ClientKind::Cli,
            checked: true,
            said: Some(ClientKind::Phone),
            device: Some("supplied device".into()),
            token: Some("supplied token".into()),
            pid: Some(42),
            program: Some("supplied program".into()),
        };
        assert_eq!(Via::local(Some(&claim), None), Via::said(ClientKind::Cli));
        let observed = Via::local(Some(&claim), Some(std::process::id()));
        assert_eq!(observed.pid, Some(std::process::id()));
        assert_eq!(
            observed.program,
            pons_platform::process::exe_of(std::process::id())
                .map(|p| p.to_string_lossy().into_owned())
        );
        assert!(!observed.checked);
        assert_eq!(
            (observed.device, observed.token, observed.said),
            (None, None, None)
        );
    }

    #[test]
    fn it_reads_as_one_line() {
        let phone = Via {
            client: ClientKind::Phone,
            checked: true,
            said: None,
            device: Some("iPhone".into()),
            token: Some("ab12".into()),
            pid: None,
            program: None,
        };
        assert_eq!(phone.describe(), "phone \"iPhone\" (token ab12)");
        let mut cli = Via::said(ClientKind::Cli);
        cli.pid = Some(7);
        cli.program = Some("/usr/local/bin/pons".into());
        assert_eq!(cli.describe(), "cli (its word; /usr/local/bin/pons, pid 7)");
        let json = serde_json::to_value(&phone).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"client": "phone", "checked": true, "device": "iPhone", "token": "ab12"})
        );
        assert!(serde_json::from_value::<Via>(serde_json::json!({"client": "fax"})).is_err());
    }
}
