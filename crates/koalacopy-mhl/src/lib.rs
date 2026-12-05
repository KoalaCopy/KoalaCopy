//! Strict ASC MHL v2.0 subset pinned to ASC reference implementation 1.2.
use koalacopy_hash::{HashAlgorithm, HashDigestMap};
use koalacopy_vfs::{capture_file_identity, compute_readback_hashes, reject_link_components};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
mod parse;
mod publish;
pub use publish::{
    write_or_append_generation, write_or_append_generation_with_fault, MhlPublicationFault,
    MhlPublicationStage,
};
pub const ASCMHL_DIR_NAME: &str = "ascmhl";
pub const ASCMHL_CHAIN_FILE: &str = "ascmhl_chain.xml";
pub const REFERENCE_COMMIT: &str = "0fb61f1e4c7c1c3ff422449aa6f091ce0d3b7687";
pub const VALIDATION_POLICY_VERSION: u32 = 1;
#[derive(Debug, Error)]
pub enum MhlError {
    #[error("Invalid ASC MHL: {0}")]
    Invalid(String),
    #[error("Unsupported ASC MHL structure: {0}")]
    Unsupported(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("XML error: {0}")]
    Xml(#[from] quick_xml::Error),
    #[error("XML text error: {0}")]
    XmlText(String),
    #[error("UTF-8 error: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
    #[error("hash error: {0}")]
    Hash(#[from] koalacopy_hash::HashError),
    #[error("readback error: {0}")]
    Readback(#[from] koalacopy_vfs::UncachedIoError),
    #[error("no ASC MHL chain found in '{0}'")]
    MissingChain(PathBuf),
    #[error("MHL journal error: {0}")]
    Journal(#[from] serde_json::Error),
}
impl MhlError {
    pub fn inspection_status(&self) -> MhlInspectionStatus {
        match self {
            Self::Unsupported(_) => MhlInspectionStatus::Unsupported,
            Self::MissingChain(_) => MhlInspectionStatus::Absent,
            _ => MhlInspectionStatus::Invalid,
        }
    }
}
fn invalid(message: impl Into<String>) -> MhlError {
    MhlError::Invalid(message.into())
}
fn unsupported(message: impl Into<String>) -> MhlError {
    MhlError::Unsupported(message.into())
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MhlInspectionStatus {
    Absent,
    Valid,
    Invalid,
    Unsupported,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MhlInspection {
    pub status: MhlInspectionStatus,
    pub generation_count: usize,
    pub current_file_count: usize,
    pub scope: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MhlFileRecord {
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_unix_secs: i64,
    pub hashes: HashDigestMap,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MhlCreatorInfo {
    pub tool_name: String,
    pub tool_version: String,
    pub host_name: String,
    pub author_name: Option<String>,
    pub process_type: String,
}
impl Default for MhlCreatorInfo {
    fn default() -> Self {
        Self {
            tool_name: "KoalaCopy".into(),
            tool_version: env!("CARGO_PKG_VERSION").into(),
            host_name: std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "koalacopy-host".into()),
            author_name: None,
            process_type: "transfer".into(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainEntry {
    pub sequence_nr: u32,
    pub file_name: String,
    /// Compatibility field name: strict chains always contain C4.
    pub c4_or_xxh64: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerificationMismatch {
    pub rel_path: String,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MhlVerifyReport {
    pub root_path: PathBuf,
    pub generation_nr: u32,
    pub manifest_file: String,
    pub checked_files: usize,
    pub verified_bytes: u64,
    pub mismatches: Vec<VerificationMismatch>,
    #[serde(default)]
    pub strict_validation_passed: bool,
    #[serde(default)]
    pub validation_policy_version: u32,
    #[serde(default)]
    pub chain_generations: usize,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub cache_bypassed: bool,
}
impl MhlVerifyReport {
    pub fn is_valid(&self) -> bool {
        self.validation_policy_version == VALIDATION_POLICY_VERSION
            && self.strict_validation_passed
            && self.checked_files > 0
            && self.mismatches.is_empty()
    }
}
pub fn parse_chain_file(path: &Path) -> Result<Vec<ChainEntry>, MhlError> {
    parse::chain(&parse::read_xml(path)?)
}
pub fn parse_generation_manifest(path: &Path) -> Result<Vec<MhlFileRecord>, MhlError> {
    Ok(parse::manifest(&parse::read_xml(path)?)?.files)
}
pub(crate) struct History {
    pub chain: Vec<ChainEntry>,
    pub records: BTreeMap<String, MhlFileRecord>,
    pub raw_manifests: Vec<Vec<u8>>,
    pub complete: bool,
    pub ignores: Vec<String>,
}
pub(crate) fn path_key(value: &str) -> String {
    if cfg!(windows) {
        value.to_lowercase()
    } else {
        value.to_string()
    }
}
fn find_nested(root: &Path, top: bool) -> Result<bool, MhlError> {
    for item in fs::read_dir(root)? {
        let item = item?;
        let kind = item.file_type()?;
        let name = item.file_name();
        let name = name.to_string_lossy();
        if name.eq_ignore_ascii_case(ASCMHL_DIR_NAME) && kind.is_dir() {
            if !top {
                return Ok(true);
            } else {
                continue;
            }
        }
        if kind.is_symlink() {
            return Err(unsupported(format!(
                "linked filesystem entry: {}",
                item.path().display()
            )));
        }
        if kind.is_dir() {
            reject_link_components(&item.path())?;
            if find_nested(&item.path(), false)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(crate) fn load_history(root: &Path) -> Result<Option<History>, MhlError> {
    reject_link_components(root)?;
    if !root.is_dir() {
        return Err(invalid(format!(
            "MHL root is not an available directory: {}",
            root.display()
        )));
    }
    if find_nested(root, true)? {
        return Err(unsupported(
            "nested ASC MHL histories require reference/collection semantics",
        ));
    }
    let folder = root.join(ASCMHL_DIR_NAME);
    let chain_path = folder.join(ASCMHL_CHAIN_FILE);
    if !folder.try_exists()? || folder.is_file() {
        return Ok(None);
    }
    reject_link_components(&folder)?;
    if !folder.is_dir() || !chain_path.try_exists()? {
        return Err(invalid(
            "ascmhl exists without a committed ascmhl_chain.xml",
        ));
    }
    if folder.join("ascmhl_collection.xml").try_exists()? {
        return Err(unsupported("ASC MHL collections"));
    }
    let chain = parse_chain_file(&chain_path)?;
    let mut records = BTreeMap::<String, MhlFileRecord>::new();
    let mut names = BTreeMap::<String, String>::new();
    let mut raw_manifests = Vec::new();
    let mut complete = false;
    let mut ignores = Vec::new();
    for entry in &chain {
        let raw = parse::read_xml(&folder.join(&entry.file_name))?;
        if parse::c4(&raw) != entry.c4_or_xxh64 {
            return Err(invalid(format!(
                "chain digest mismatch: {}",
                entry.file_name
            )));
        }
        let manifest = parse::manifest(&raw)?;
        for record in manifest.files {
            let key = path_key(&record.rel_path);
            if names.get(&key).is_some_and(|old| old != &record.rel_path) {
                return Err(unsupported("case-only path changes"));
            }
            names.insert(key, record.rel_path.clone());
            if let Some(old) = records.get_mut(&record.rel_path) {
                if old.size_bytes != record.size_bytes {
                    return Err(invalid(format!(
                        "historical size changed: {}",
                        record.rel_path
                    )));
                }
                if !old
                    .hashes
                    .keys()
                    .any(|algorithm| record.hashes.contains_key(algorithm))
                {
                    return Err(unsupported(format!(
                        "no common verifiable algorithm across generations: {}",
                        record.rel_path
                    )));
                }
                for (algorithm, digest) in record.hashes {
                    if !old.hashes.contains_key(&algorithm)
                        && !manifest
                            .original_hashes
                            .contains(&(record.rel_path.clone(), algorithm))
                    {
                        return Err(unsupported("new media digest has no original hash action"));
                    }
                    if old
                        .hashes
                        .get(&algorithm)
                        .is_some_and(|previous| !previous.eq_ignore_ascii_case(&digest))
                    {
                        return Err(invalid(format!(
                            "historical hash changed: {} ({algorithm})",
                            record.rel_path
                        )));
                    }
                    old.hashes.entry(algorithm).or_insert(digest);
                }
            } else {
                if record.hashes.keys().any(|algorithm| {
                    !manifest
                        .original_hashes
                        .contains(&(record.rel_path.clone(), *algorithm))
                }) {
                    return Err(unsupported(format!(
                        "first observation has no original hash action: {}",
                        record.rel_path
                    )));
                }
                records.insert(record.rel_path.clone(), record);
            }
        }
        parse::validate_directory_hashes(
            &records,
            &manifest.directories,
            manifest.root_hash.as_ref(),
        )?;
        if manifest.root_hash.is_some() {
            complete = true;
        }
        // The reference implementation uses the latest generation's ignore rules.
        ignores = manifest.ignores;
        raw_manifests.push(raw);
    }
    if records.is_empty() {
        return Err(invalid("chain contains no current verifiable files"));
    }
    if records.keys().any(|path| {
        path.split('/').any(|part| {
            ignores
                .iter()
                .any(|pattern| parse::ignore_matches(pattern, part))
        })
    }) {
        return Err(unsupported("latest ignore rules remove previously tracked files; deletion/ignore transitions require explicit support"));
    }
    Ok(Some(History {
        chain,
        records,
        raw_manifests,
        complete,
        ignores,
    }))
}
pub fn inspect_source_mhl(root: &Path) -> Result<MhlInspection, MhlError> {
    reject_link_components(root)?;
    if root.is_file() {
        return Ok(MhlInspection {
            status: MhlInspectionStatus::Absent,
            generation_count: 0,
            current_file_count: 0,
            scope: "single_file".into(),
        });
    }
    Ok(match load_history(root)? {
        None => MhlInspection {
            status: MhlInspectionStatus::Absent,
            generation_count: 0,
            current_file_count: 0,
            scope: "none".into(),
        },
        Some(history) => MhlInspection {
            status: MhlInspectionStatus::Valid,
            generation_count: history.chain.len(),
            current_file_count: history.records.len(),
            scope: if history.complete {
                "complete_directory"
            } else {
                "tracked_files"
            }
            .into(),
        },
    })
}
/// Compatibility name: validates every generation and returns the supported current tracked set.
pub fn load_latest_generation_records(
    root: &Path,
) -> Result<Option<(u32, String, BTreeMap<String, MhlFileRecord>)>, MhlError> {
    Ok(load_history(root)?.map(|history| {
        let last = history.chain.last().unwrap();
        (last.sequence_nr, last.file_name.clone(), history.records)
    }))
}
fn disk_files(
    root: &Path,
    at: &Path,
    ignores: &[String],
    output: &mut Vec<String>,
) -> Result<(), MhlError> {
    for item in fs::read_dir(at)? {
        let item = item?;
        let name = item.file_name();
        let name = name.to_string_lossy();
        if (at == root && name == ASCMHL_DIR_NAME && item.file_type()?.is_dir())
            || ignores
                .iter()
                .any(|pattern| parse::ignore_matches(pattern, &name))
        {
            continue;
        }
        reject_link_components(&item.path())?;
        let kind = item.file_type()?;
        if kind.is_dir() {
            disk_files(root, &item.path(), ignores, output)?
        } else if kind.is_file() {
            output.push(
                item.path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        } else {
            return Err(unsupported("non-regular filesystem entry"));
        }
    }
    Ok(())
}

/// Check current files against MHL metadata before a transfer, without reading
/// or hashing media payloads. This does not verify recorded content digests.
pub fn validate_source_mhl_metadata(root: &Path) -> Result<(), MhlError> {
    let Some(history) = load_history(root)? else {
        return Ok(());
    };
    for record in history.records.values() {
        let path = root.join(&record.rel_path);
        reject_link_components(&path).map_err(|error| {
            invalid(format!(
                "invalid current file path {}: {error}",
                record.rel_path
            ))
        })?;
        // Opening a readable handle detects access failures; metadata() does
        // not read the file's payload.
        let metadata = fs::File::open(&path)
            .and_then(|file| file.metadata())
            .map_err(|error| {
                invalid(format!(
                    "missing/unreadable current file {}: {error}",
                    record.rel_path
                ))
            })?;
        if !metadata.is_file() || metadata.len() != record.size_bytes {
            return Err(invalid(format!(
                "current file size/type differs from history: {}",
                record.rel_path
            )));
        }
    }
    if history.complete {
        let mut present = Vec::new();
        disk_files(root, root, &history.ignores, &mut present)
            .map_err(|error| invalid(format!("cannot inspect complete directory metadata: {error}")))?;
        for relative in present {
            if !history.records.contains_key(&relative) {
                return Err(invalid(format!(
                    "current file has no required history record: {relative}"
                )));
            }
        }
    }
    Ok(())
}

pub fn verify_directory_against_mhl(root: &Path) -> Result<MhlVerifyReport, MhlError> {
    let history = load_history(root)?.ok_or_else(|| MhlError::MissingChain(root.to_path_buf()))?;
    let last = history.chain.last().unwrap();
    let mut mismatches = Vec::new();
    let mut bytes = 0;
    let mut checked = 0;
    let mut bypassed = true;
    for record in history.records.values() {
        let path = root.join(&record.rel_path);
        reject_link_components(&path)?;
        let before = match capture_file_identity(&path) {
            Ok(identity) => identity,
            Err(error) => {
                mismatches.push(VerificationMismatch {
                    rel_path: record.rel_path.clone(),
                    reason: format!("missing/unreadable current file: {error}"),
                });
                continue;
            }
        };
        if !path.is_file() || before.len != record.size_bytes {
            mismatches.push(VerificationMismatch {
                rel_path: record.rel_path.clone(),
                reason: "current file size/type differs from history".into(),
            });
            continue;
        }
        let result = compute_readback_hashes(
            &path,
            &record
                .hashes
                .keys()
                .copied()
                .collect::<Vec<HashAlgorithm>>(),
            2 * 1024 * 1024,
        )?;
        checked += 1;
        bytes += result.bytes_read;
        bypassed &= result.cache_bypassed;
        if before != capture_file_identity(&path)? || result.bytes_read != record.size_bytes {
            mismatches.push(VerificationMismatch {
                rel_path: record.rel_path.clone(),
                reason: "file changed during verification".into(),
            });
            continue;
        }
        for (algorithm, expected) in &record.hashes {
            if !result
                .digests
                .get(algorithm)
                .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
            {
                mismatches.push(VerificationMismatch {
                    rel_path: record.rel_path.clone(),
                    reason: format!("{algorithm} differs from recorded original digest"),
                });
            }
        }
    }
    if history.complete {
        let mut present = Vec::new();
        disk_files(root, root, &history.ignores, &mut present)?;
        for relative in present {
            if !history.records.contains_key(&relative) {
                mismatches.push(VerificationMismatch {
                    rel_path: relative,
                    reason: "current file has no required history record".into(),
                });
            }
        }
    }
    if load_history(root)?.is_none_or(|current| current.chain != history.chain) {
        mismatches.push(VerificationMismatch {
            rel_path: "ascmhl/ascmhl_chain.xml".into(),
            reason: "history changed during media verification".into(),
        });
    }
    Ok(MhlVerifyReport {
        root_path: root.to_path_buf(),
        generation_nr: last.sequence_nr,
        manifest_file: last.file_name.clone(),
        checked_files: checked,
        verified_bytes: bytes,
        strict_validation_passed: checked > 0
            && checked == history.records.len()
            && mismatches.is_empty(),
        validation_policy_version: VALIDATION_POLICY_VERSION,
        chain_generations: history.chain.len(),
        scope: if history.complete {
            "complete_directory"
        } else {
            "tracked_files"
        }
        .into(),
        cache_bypassed: bypassed && checked > 0,
        mismatches,
    })
}

#[cfg(test)]
mod tests;
