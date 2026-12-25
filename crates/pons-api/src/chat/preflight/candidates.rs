//! Compare untrusted, redacted observations without reading a state file.
//! The result can identify contradictions or suggest a read to recheck.
//! It cannot confer authority, establish absence or select a writer.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Read {
    Visible,
    Denied,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Source {
    Backend,
    LocalCopy,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Capability {
    Available,
    Denied,
    Unavailable,
    #[default]
    Unknown,
}

/// Caller observations for the same read, identity and destination.
/// Never include an identity, executable path or credentials.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct ReadPath {
    device_policy: Capability,
    repository_policy: Capability,
    execution_identity: Capability,
    required_tool: Capability,
    target_reachability: Capability,
    resource_permission: Capability,
}

/// One device's report for one module. Tags are opaque lowercase SHA-256
/// fingerprints of non-secret identifiers. Never supply raw state or tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    /// Module key from this device's preflight.
    module_key: String,
    device_tag: String,
    /// Logical destination, including environment and workspace.
    target_tag: String,
    /// Full checkout HEAD if observed.
    revision: Option<String>,
    /// Visibility of the actual resource, independent of local state access.
    resource_read: Read,
    /// Optional evidence for a read-only path. Missing checks are unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_path: Option<ReadPath>,
    source: Source,
    /// Backend identity, including workspace, if known.
    backend_tag: Option<String>,
    lineage_tag: Option<String>,
    serial: Option<u64>,
    /// Redacted snapshot identity from a trusted observer if available.
    snapshot_tag: Option<String>,
    /// Whether a preview proposes recreating an existing resource.
    recreation: Option<bool>,
}

impl Candidate {
    /// Keep each device independent. A known refusal takes priority over
    /// probing for missing evidence elsewhere on the same device.
    fn read_gap(&self, expected: Option<&str>) -> Option<(&'static str, Capability)> {
        use Capability::*;
        let path = self.read_path.clone().unwrap_or_default();
        let revision = match (expected, self.revision.as_deref()) {
            (None, _) => ("expected_revision", Unknown),
            (Some(_), None) => ("checkout_revision", Unknown),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => ("reviewed_revision", Available),
            _ => ("reviewed_revision", Unavailable),
        };
        let checks = [
            ("device_policy", path.device_policy),
            ("repository_policy", path.repository_policy),
            ("execution_identity", path.execution_identity),
            ("resource_permission", path.resource_permission),
            (
                "resource_read",
                match self.resource_read {
                    Read::Visible => Available,
                    Read::Unknown => Unknown,
                    Read::Denied => Denied,
                },
            ),
            revision,
            ("required_tool", path.required_tool),
            ("target_reachability", path.target_reachability),
        ];
        [Denied, Unavailable, Unknown]
            .into_iter()
            .find_map(|status| checks.iter().copied().find(|(_, value)| *value == status))
    }
}

impl std::str::FromStr for Candidate {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(value).map_err(|_| "expected a redacted preflight candidate")
    }
}

fn tag(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && value.bytes().any(|b| b != b'0')
}

pub(super) fn compare(
    rows: &[Candidate],
    module: &str,
    expected: Option<&str>,
) -> Result<Value, String> {
    if !(1..=16).contains(&rows.len()) {
        return Err("compare between one and sixteen devices".into());
    }
    let mut devices = BTreeSet::new();
    let mut backends = BTreeSet::new();
    let mut lineages = BTreeSet::new();
    let mut serials = BTreeMap::new();
    let mut snapshots = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    let mut gaps = BTreeSet::new();
    let mut reads = Vec::new();
    let mut paths = Vec::new();
    let mut read_gaps = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.module_key != module || row.target_tag != rows[0].target_tag {
            return Err("compare one module and destination at a time".into());
        }
        if !tag(&row.device_tag)
            || !tag(&row.target_tag)
            || [&row.backend_tag, &row.lineage_tag, &row.snapshot_tag]
                .into_iter()
                .flatten()
                .any(|s| !tag(s))
            || row
                .revision
                .as_deref()
                .is_some_and(|s| !super::valid_revision(s))
            || row.serial.is_some_and(|n| n > 9_007_199_254_740_991)
            || !devices.insert(&row.device_tag)
        {
            return Err("invalid or duplicate device observation".into());
        }
        if let Some(id) = &row.backend_tag {
            backends.insert(id);
        }
        if let Some(id) = &row.lineage_tag {
            lineages.insert(id);
            if let Some(serial) = row.serial
                && serials
                    .insert(id, serial)
                    .is_some_and(|previous| previous != serial)
            {
                conflicts.insert("serial_difference");
            }
        }
        if let (Some(lineage), Some(serial), Some(snapshot)) =
            (&row.lineage_tag, row.serial, &row.snapshot_tag)
            && snapshots
                .insert((lineage, serial), snapshot)
                .is_some_and(|prior| prior != snapshot)
        {
            conflicts.insert("divergent_snapshot");
        }
        if row.backend_tag.is_none() || row.source == Source::Unknown {
            gaps.insert("state_provenance");
        }
        if row.lineage_tag.is_none() || row.serial.is_none() || row.snapshot_tag.is_none() {
            gaps.insert("state_identity");
        }
        if row.recreation == Some(true) {
            conflicts.insert("suspected_recreation");
        }
        if row.recreation.is_none() {
            gaps.insert("preview");
        }
        let gap = row.read_gap(expected);
        if let Some((capability, status)) = gap {
            read_gaps.push(json!({"index":index,"capability":capability,"status":status}));
        } else {
            paths.push(index);
        }
        if row.resource_read != Read::Visible {
            gaps.insert(if row.resource_read == Read::Denied {
                "resource_read_denied"
            } else {
                "resource_read_unknown"
            });
        } else if !matches!(gap, Some((_, Capability::Denied | Capability::Unavailable)))
            && expected
                .zip(row.revision.as_deref())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            reads.push(index);
        }
    }
    if backends.len() > 1 {
        conflicts.insert("backend_conflict");
    }
    if lineages.len() > 1 {
        conflicts.insert("lineage_conflict");
    }
    if !rows
        .iter()
        .any(|row| row.source == Source::Backend && row.backend_tag.is_some())
    {
        gaps.insert("backend_observation");
    }
    if expected.is_none() {
        gaps.insert("expected_revision");
    } else if reads.is_empty() {
        gaps.insert("matching_read_path");
    }
    Ok(json!({
        "source":"caller_observations",
        "device_count":rows.len(),
        "read_indexes_to_recheck":reads,
        "complete_read_indexes_to_recheck":paths,
        "read_gaps":read_gaps,
        "conflicts":conflicts,
        "missing":gaps,
        "authority":"unverified",
        "changes_allowed":false
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(tag: &str) -> Candidate {
        Candidate {
            module_key: "a".repeat(64),
            device_tag: tag.repeat(64),
            target_tag: "b".repeat(64),
            revision: Some("c".repeat(40)),
            resource_read: Read::Visible,
            read_path: None,
            source: Source::Backend,
            backend_tag: Some("d".repeat(64)),
            lineage_tag: Some("e".repeat(64)),
            serial: Some(1042),
            snapshot_tag: Some("f".repeat(64)),
            recreation: Some(false),
        }
    }

    fn check(rows: &[Candidate]) -> Result<Value, String> {
        compare(rows, &"a".repeat(64), Some(&"c".repeat(40)))
    }

    #[test]
    fn higher_serial_and_restricted_identity_do_not_establish_authority() {
        let mut newer = device("2");
        newer.serial = Some(1099);
        newer.source = Source::LocalCopy;
        newer.resource_read = Read::Denied;
        newer.recreation = Some(true);
        let result = check(&[newer, device("1")]).unwrap();
        assert_eq!(result["read_indexes_to_recheck"], json!([1]));
        assert_eq!(result["missing"], json!(["resource_read_denied"]));
        assert_eq!(
            result["conflicts"],
            json!(["serial_difference", "suspected_recreation"])
        );
        assert_eq!(result["changes_allowed"], false);
        for marker in ["1099", "1042", &"e".repeat(64), &"f".repeat(64)] {
            assert!(!result.to_string().contains(marker));
        }
    }

    #[test]
    fn equal_files_and_claimed_access_never_grant_permission() {
        let result = check(&[device("1"), device("2")]).unwrap();
        assert_eq!(result["authority"], "unverified");
        assert_eq!(result["changes_allowed"], false);
        assert_eq!(result["conflicts"], json!([]));
        let mut copy = device("2");
        copy.backend_tag = Some("1".repeat(64));
        copy.lineage_tag = Some("2".repeat(64));
        let result = check(&[device("1"), copy]).unwrap();
        assert_eq!(
            result["conflicts"],
            json!(["backend_conflict", "lineage_conflict"])
        );
        let mut fork = device("2");
        fork.snapshot_tag = Some("a".repeat(64));
        assert_eq!(
            check(&[device("1"), fork]).unwrap()["conflicts"],
            json!(["divergent_snapshot"])
        );
    }

    #[test]
    fn incomplete_evidence_cannot_fill_gaps_on_other_devices() {
        let mut a = device("1");
        a.resource_read = Read::Unknown;
        a.source = Source::Unknown;
        a.backend_tag = None;
        a.snapshot_tag = None;
        a.recreation = None;
        let mut b = device("2");
        b.source = Source::LocalCopy;
        b.revision = None;
        b.serial = Some(4);
        let result = check(&[a, b]).unwrap();
        assert_eq!(result["read_indexes_to_recheck"], json!([]));
        assert_eq!(result["conflicts"], json!(["serial_difference"]));
        assert_eq!(
            result["missing"],
            json!([
                "backend_observation",
                "matching_read_path",
                "preview",
                "resource_read_unknown",
                "state_identity",
                "state_provenance"
            ])
        );
    }

    #[test]
    fn missing_capabilities_never_combine_across_devices() {
        use Capability::*;
        let full = ReadPath {
            device_policy: Available,
            repository_policy: Available,
            execution_identity: Available,
            required_tool: Available,
            target_reachability: Available,
            resource_permission: Available,
        };
        let mut a = device("1");
        let mut b = device("2");
        let mut c = device("3");
        a.read_path = Some(ReadPath {
            required_tool: Unavailable,
            ..full.clone()
        });
        b.read_path = Some(ReadPath {
            execution_identity: Unknown,
            ..full.clone()
        });
        c.read_path = Some(ReadPath {
            repository_policy: Denied,
            ..Default::default()
        });
        let report = check(&[a.clone(), b.clone(), c.clone()]).unwrap();
        assert_eq!(report["read_indexes_to_recheck"], json!([1]));
        assert_eq!(report["complete_read_indexes_to_recheck"], json!([]));
        assert_eq!(
            report["read_gaps"],
            json!([
                {"index":0,"capability":"required_tool","status":"unavailable"},
                {"index":1,"capability":"execution_identity","status":"unknown"},
                {"index":2,"capability":"repository_policy","status":"denied"}
            ])
        );
        b.read_path = Some(full);
        let report = check(&[c, b, a]).unwrap();
        assert_eq!(report["complete_read_indexes_to_recheck"], json!([1]));
        assert_eq!(report["changes_allowed"], false);
        let mut raw = json!(device("4"));
        raw["read_path"] = json!({"token":"private"});
        assert!(serde_json::from_value::<Candidate>(raw).is_err());
    }

    #[test]
    fn another_lineage_cannot_hide_a_serial_conflict() {
        let mut b = device("2");
        b.serial = Some(9);
        let mut c = device("3");
        c.lineage_tag = Some("1".repeat(64));
        assert_eq!(
            check(&[device("1"), c, b]).unwrap()["conflicts"],
            json!(["lineage_conflict", "serial_difference"])
        );
    }

    #[test]
    fn reject_mixed_scopes_duplicate_devices_and_free_text() {
        let mut other = device("2");
        other.module_key = "c".repeat(64);
        assert!(check(&[device("1"), other]).is_err());
        let mut other = device("2");
        other.target_tag = "a".repeat(64);
        assert!(check(&[device("1"), other]).is_err());
        assert!(check(&[device("1"), device("1")]).is_err());
        assert!(check(&[]).is_err());
        assert!(check(&vec![device("1"); 17]).is_err());
        let mut invalid = device("1");
        invalid.lineage_tag = Some("private-marker".into());
        assert!(!check(&[invalid]).unwrap_err().contains("private-marker"));
        let mut raw = json!(device("1"));
        raw["outputs"] = json!({"unexpected":true});
        assert!(serde_json::from_value::<Candidate>(raw).is_err());
    }
}
