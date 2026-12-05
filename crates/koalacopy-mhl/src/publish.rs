use super::*;
use chrono::{TimeZone, Utc};
use koalacopy_vfs::{
    acquire_runtime_lease, commit_new_file_no_replace_guarded, commit_replace_if_unchanged_guarded,
    protect_file_for_commit, reject_hardlinked_file, sync_file_physical,
};
use quick_xml::{
    events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event},
    Writer,
};
use std::io::{Cursor, Read, Write};
use uuid::Uuid;

const JOURNAL: &str = ".koalacopy_pending.json";
const LOCK: &str = ".koalacopy_publish.runtime.lock";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MhlPublicationStage {
    BeforeManifestSync,
    AfterManifestPublish,
    BeforeChainPublish,
    AfterChainPublish,
}
pub trait MhlPublicationFault {
    fn at_stage(&self, _stage: MhlPublicationStage) -> std::io::Result<()> {
        Ok(())
    }
}
struct NoFault;
impl MhlPublicationFault for NoFault {}
#[derive(Serialize, Deserialize)]
struct StagedManifest {
    entry: ChainEntry,
    temporary: Option<String>,
    temporary_identity: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Journal {
    version: u32,
    previous_chain_c4: Option<String>,
    manifests: Vec<StagedManifest>,
}
struct Temporary {
    name: String,
    identity: koalacopy_vfs::FileIdentity,
}

fn text(writer: &mut Writer<Cursor<Vec<u8>>>, name: &str, value: &str) -> Result<(), MhlError> {
    writer.write_event(Event::Start(BytesStart::new(name)))?;
    writer.write_event(Event::Text(BytesText::new(value)))?;
    writer.write_event(Event::End(BytesEnd::new(name)))?;
    Ok(())
}
fn generation_xml(
    records: &[MhlFileRecord],
    old: &BTreeMap<String, MhlFileRecord>,
    creator: &MhlCreatorInfo,
) -> Result<Vec<u8>, MhlError> {
    if !matches!(creator.process_type.as_str(), "transfer" | "in-place") {
        return Err(unsupported(
            "generation process must be transfer or in-place",
        ));
    }
    let mut writer = Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2);
    writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    let mut root = BytesStart::new("hashlist");
    root.push_attribute(("version", "2.0"));
    root.push_attribute(("xmlns", "urn:ASC:MHL:v2.0"));
    writer.write_event(Event::Start(root))?;
    writer.write_event(Event::Start(BytesStart::new("creatorinfo")))?;
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    text(&mut writer, "creationdate", &now)?;
    text(&mut writer, "hostname", &creator.host_name)?;
    let mut tool = BytesStart::new("tool");
    tool.push_attribute(("version", creator.tool_version.as_str()));
    writer.write_event(Event::Start(tool))?;
    writer.write_event(Event::Text(BytesText::new(&creator.tool_name)))?;
    writer.write_event(Event::End(BytesEnd::new("tool")))?;
    if let Some(author) = &creator.author_name {
        text(&mut writer, "author", author)?;
    }
    writer.write_event(Event::End(BytesEnd::new("creatorinfo")))?;
    writer.write_event(Event::Start(BytesStart::new("processinfo")))?;
    text(&mut writer, "process", &creator.process_type)?;
    writer.write_event(Event::Start(BytesStart::new("ignore")))?;
    for pattern in parse::STANDARD_IGNORES {
        if !records
            .iter()
            .map(|record| record.rel_path.as_str())
            .chain(old.keys().map(String::as_str))
            .any(|path| {
                path.split('/')
                    .any(|part| parse::ignore_matches(pattern, part))
            })
        {
            text(&mut writer, "pattern", pattern)?;
        }
    }
    writer.write_event(Event::End(BytesEnd::new("ignore")))?;
    writer.write_event(Event::End(BytesEnd::new("processinfo")))?;
    writer.write_event(Event::Start(BytesStart::new("hashes")))?;
    for record in records {
        writer.write_event(Event::Start(BytesStart::new("hash")))?;
        let mut path = BytesStart::new("path");
        let size = record.size_bytes.to_string();
        path.push_attribute(("size", size.as_str()));
        let modified = Utc
            .timestamp_opt(record.mtime_unix_secs, 0)
            .single()
            .ok_or_else(|| invalid("record modification time out of range"))?
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        path.push_attribute(("lastmodificationdate", modified.as_str()));
        writer.write_event(Event::Start(path))?;
        writer.write_event(Event::Text(BytesText::new(&record.rel_path)))?;
        writer.write_event(Event::End(BytesEnd::new("path")))?;
        // Official XSD sequence order. SHA256 remains in media reports and is never emitted as nonstandard XML.
        for algorithm in [
            HashAlgorithm::Md5,
            HashAlgorithm::Xxh128,
            HashAlgorithm::Xxh3,
            HashAlgorithm::Xxh64,
        ] {
            if let Some(digest) = record.hashes.get(&algorithm) {
                let mut tag = BytesStart::new(algorithm.as_mhl_tag());
                let original = !old
                    .get(&record.rel_path)
                    .is_some_and(|previous| previous.hashes.contains_key(&algorithm));
                tag.push_attribute(("action", if original { "original" } else { "verified" }));
                tag.push_attribute(("hashdate", now.as_str()));
                writer.write_event(Event::Start(tag))?;
                writer.write_event(Event::Text(BytesText::new(&digest.to_ascii_lowercase())))?;
                writer.write_event(Event::End(BytesEnd::new(algorithm.as_mhl_tag())))?;
            }
        }
        writer.write_event(Event::End(BytesEnd::new("hash")))?;
    }
    writer.write_event(Event::End(BytesEnd::new("hashes")))?;
    writer.write_event(Event::End(BytesEnd::new("hashlist")))?;
    Ok(writer.into_inner().into_inner())
}
pub(crate) fn chain_xml(entries: &[ChainEntry]) -> Result<Vec<u8>, MhlError> {
    let mut writer = Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2);
    writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    let mut root = BytesStart::new("ascmhldirectory");
    root.push_attribute(("xmlns", "urn:ASC:MHL:DIRECTORY:v2.0"));
    writer.write_event(Event::Start(root))?;
    for entry in entries {
        let mut node = BytesStart::new("hashlist");
        let sequence = entry.sequence_nr.to_string();
        node.push_attribute(("sequencenr", sequence.as_str()));
        writer.write_event(Event::Start(node))?;
        text(&mut writer, "path", &entry.file_name)?;
        text(&mut writer, "c4", &entry.c4_or_xxh64)?;
        writer.write_event(Event::End(BytesEnd::new("hashlist")))?;
    }
    writer.write_event(Event::End(BytesEnd::new("ascmhldirectory")))?;
    Ok(writer.into_inner().into_inner())
}
fn stage(
    folder: &Path,
    bytes: &[u8],
    fault: Option<&dyn MhlPublicationFault>,
) -> Result<Temporary, MhlError> {
    let name = format!(".koalacopy.{}.part", Uuid::new_v4());
    let path = folder.join(&name);
    reject_link_components(&path)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(bytes)?;
    if let Some(fault) = fault {
        fault.at_stage(MhlPublicationStage::BeforeManifestSync)?;
    }
    sync_file_physical(&file)?;
    Ok(Temporary {
        name,
        identity: koalacopy_vfs::capture_open_file_identity(&file)?,
    })
}
fn publish_new(
    folder: &Path,
    temporary: &str,
    name: &str,
    expected: &koalacopy_vfs::FileIdentity,
) -> Result<(), MhlError> {
    parse::relative(temporary, true)?;
    parse::relative(name, true)?;
    let path = folder.join(temporary);
    let target = folder.join(name);
    reject_link_components(&path)?;
    reject_link_components(&target)?;
    reject_hardlinked_file(&target)?;
    reject_hardlinked_file(&path)?;
    let guard = protect_file_for_commit(&path)?;
    if koalacopy_vfs::capture_open_file_identity(&guard)? != *expected {
        return Err(invalid("staged manifest identity changed"));
    }
    commit_new_file_no_replace_guarded(&path, &target, &guard)?;
    Ok(())
}
fn temporary_identity(item: &StagedManifest) -> Result<Option<koalacopy_vfs::FileIdentity>, MhlError> {
    match (&item.temporary, &item.temporary_identity) {
        (None, None) => Ok(None),
        (Some(name), Some(identity)) => {
            parse::relative(name, true)?;
            let uuid = name
                .strip_prefix(".koalacopy.")
                .and_then(|name| name.strip_suffix(".part"))
                .ok_or_else(|| invalid("unsafe publication temporary filename"))?;
            if Uuid::parse_str(uuid)
                .map_err(|_| invalid("publication temporary is not an owned UUID name"))?
                .to_string()
                != uuid
            {
                return Err(invalid("noncanonical publication UUID"));
            }
            Ok(Some(serde_json::from_str(identity)?))
        }
        _ => Err(invalid(
            "publication temporary ownership identity is missing",
        )),
    }
}
fn validate_plan(journal: &Journal, folder: &Path) -> Result<Vec<ChainEntry>, MhlError> {
    if journal.version != 1 {
        return Err(unsupported("publication journal version"));
    }
    let entries = journal
        .manifests
        .iter()
        .map(|item| item.entry.clone())
        .collect::<Vec<_>>();
    parse::chain(&chain_xml(&entries)?)?;
    let mut records = BTreeMap::<String, MhlFileRecord>::new();
    for item in &journal.manifests {
        let expected = temporary_identity(item)?;
        if let Some(temp) = &item.temporary {
            let path = folder.join(temp);
            if path.try_exists()? {
                reject_hardlinked_file(&path)?;
                if Some(capture_file_identity(&path)?) != expected {
                    return Err(invalid(
                        "publication temporary no longer has its recorded identity",
                    ));
                }
            }
        }
        let final_path = folder.join(&item.entry.file_name);
        let path = if final_path.try_exists()? {
            final_path
        } else {
            let temp = item.temporary.as_deref().ok_or_else(|| {
                invalid("publication journal references a missing original manifest")
            })?;
            parse::relative(temp, true)?;
            if !temp.starts_with(".koalacopy.") || !temp.ends_with(".part") {
                return Err(invalid("unsafe journal temporary name"));
            }
            folder.join(temp)
        };
        let raw = parse::read_xml(&path)?;
        if parse::c4(&raw) != item.entry.c4_or_xxh64 {
            return Err(invalid("publication manifest digest changed"));
        }
        let manifest = parse::manifest(&raw)?;
        for file in manifest.files {
            if let Some(old) = records.get_mut(&file.rel_path) {
                if old.size_bytes != file.size_bytes
                    || !old.hashes.keys().any(|key| file.hashes.contains_key(key))
                {
                    return Err(invalid("incompatible staged history"));
                }
                for (algorithm, digest) in file.hashes {
                    if !old.hashes.contains_key(&algorithm)
                        && !manifest
                            .original_hashes
                            .contains(&(file.rel_path.clone(), algorithm))
                    {
                        return Err(unsupported(
                            "staged new media digest has no original hash action",
                        ));
                    }
                    if old
                        .hashes
                        .get(&algorithm)
                        .is_some_and(|expected| expected != &digest)
                    {
                        return Err(invalid("staged history changed original digest"));
                    }
                    old.hashes.insert(algorithm, digest);
                }
            } else {
                if file.hashes.keys().any(|algorithm| {
                    !manifest
                        .original_hashes
                        .contains(&(file.rel_path.clone(), *algorithm))
                }) {
                    return Err(unsupported(
                        "staged history first observation has no original action",
                    ));
                }
                records.insert(file.rel_path.clone(), file);
            }
        }
        parse::validate_directory_hashes(
            &records,
            &manifest.directories,
            manifest.root_hash.as_ref(),
        )?;
    }
    if records.is_empty() {
        return Err(invalid("publication journal has no verifiable records"));
    }
    Ok(entries)
}
fn recover_pending(
    folder: &Path,
    fault: &dyn MhlPublicationFault,
) -> Result<Option<PathBuf>, MhlError> {
    let journal_path = folder.join(JOURNAL);
    if !journal_path.try_exists()? {
        return Ok(None);
    }
    reject_link_components(&journal_path)?;
    reject_hardlinked_file(&journal_path)?;
    let journal_guard = protect_file_for_commit(&journal_path)?;
    if journal_guard.metadata()?.len() > 64 * 1024 * 1024 {
        return Err(invalid("publication journal exceeds size limit"));
    }
    let mut raw_journal = Vec::new();
    journal_guard.try_clone()?.read_to_end(&mut raw_journal)?;
    let journal: Journal = serde_json::from_slice(&raw_journal)?;
    let entries = validate_plan(&journal, folder)?;
    let chain_bytes = chain_xml(&entries)?;
    let chain_path = folder.join(ASCMHL_CHAIN_FILE);
    let current = if chain_path.try_exists()? {
        Some(parse::c4(&parse::read_xml(&chain_path)?))
    } else {
        None
    };
    let desired = parse::c4(&chain_bytes);
    if current.as_deref() != Some(&desired) {
        let mut interrupted_old_move = false;
        if current.is_none() {
            if let Some(expected) = &journal.previous_chain_c4 {
                for item in fs::read_dir(folder)? {
                    let item = item?;
                    let name = item.file_name().to_string_lossy().to_string();
                    if name.starts_with(".koalacopy.")
                        && name.ends_with(".recovery")
                        && item.file_type()?.is_file()
                    {
                        let raw = parse::read_xml(&item.path())?;
                        if parse::c4(&raw) == *expected {
                            let old = parse::chain(&raw)?;
                            if old.len() < entries.len() && entries[..old.len()] == old {
                                interrupted_old_move = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
        if current != journal.previous_chain_c4 && !interrupted_old_move {
            return Err(invalid(
                "chain changed after publication was prepared; refusing to replace it",
            ));
        }
        let previous = if current.is_some() {
            Some(capture_file_identity(&chain_path)?)
        } else {
            None
        };
        for item in &journal.manifests {
            if !folder.join(&item.entry.file_name).try_exists()? {
                publish_new(
                    folder,
                    item.temporary
                        .as_deref()
                        .ok_or_else(|| invalid("missing staged manifest"))?,
                    &item.entry.file_name,
                    &temporary_identity(item)?
                        .ok_or_else(|| invalid("staged ownership identity missing"))?,
                )?;
                fault.at_stage(MhlPublicationStage::AfterManifestPublish)?;
            }
        }
        let temporary = stage(folder, &chain_bytes, None)?;
        let temp_path = folder.join(&temporary.name);
        let guard = protect_file_for_commit(&temp_path)?;
        if koalacopy_vfs::capture_open_file_identity(&guard)? != temporary.identity {
            return Err(invalid("staged chain identity changed"));
        }
        fault.at_stage(MhlPublicationStage::BeforeChainPublish)?;
        reject_link_components(&chain_path)?;
        reject_hardlinked_file(&chain_path)?;
        if let Some(previous) = previous {
            commit_replace_if_unchanged_guarded(&temp_path, &chain_path, &previous, &guard)?;
        } else {
            commit_new_file_no_replace_guarded(&temp_path, &chain_path, &guard)?;
        }
        fault.at_stage(MhlPublicationStage::AfterChainPublish)?;
    }
    // Never infer deletion ownership from matching content. Retain uncertain staging
    // files and archive this exact guarded journal instead of unlinking by pathname.
    let archived = folder.join(format!(".koalacopy.{}.completed", Uuid::new_v4()));
    commit_new_file_no_replace_guarded(&journal_path, &archived, &journal_guard)?;
    Ok(Some(folder.join(&entries.last().unwrap().file_name)))
}
pub fn write_or_append_generation(
    source: Option<&Path>,
    target: &Path,
    records: &[MhlFileRecord],
    creator: &MhlCreatorInfo,
) -> Result<PathBuf, MhlError> {
    write_or_append_generation_with_fault(source, target, records, creator, &NoFault)
}
pub fn write_or_append_generation_with_fault(
    source: Option<&Path>,
    target: &Path,
    records: &[MhlFileRecord],
    creator: &MhlCreatorInfo,
    fault: &dyn MhlPublicationFault,
) -> Result<PathBuf, MhlError> {
    reject_link_components(target)?;
    if !target.is_dir() {
        return Err(invalid("target media root must already exist"));
    }
    let inherited = if let Some(root) = source {
        if root != target {
            load_history(root)?
        } else {
            None
        }
    } else {
        None
    };
    let folder = target.join(ASCMHL_DIR_NAME);
    reject_link_components(&folder)?;
    fs::create_dir_all(&folder)?;
    let _lease = acquire_runtime_lease(&folder.join(".koalacopy_publish"))?;
    let recovered = recover_pending(&folder, fault)?;
    let existing = if folder.join(ASCMHL_CHAIN_FILE).try_exists()? {
        load_history(target)?
    } else {
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name != LOCK && !(name.starts_with(".koalacopy.") && name.ends_with(".part")) {
                return Err(invalid(
                    "uncommitted/unrecognized files in target ascmhl folder",
                ));
            }
        }
        None
    };
    let history = match (existing, inherited) {
        (Some(target_history), Some(source_history)) => {
            let common = target_history.chain.len().min(source_history.chain.len());
            if target_history.chain[..common] != source_history.chain[..common] {
                return Err(invalid(
                    "source and destination have divergent ASC MHL histories",
                ));
            }
            Some(
                if target_history.chain.len() >= source_history.chain.len() {
                    target_history
                } else {
                    source_history
                },
            )
        }
        (Some(history), None) | (None, Some(history)) => Some(history),
        (None, None) => None,
    };
    let old = history
        .as_ref()
        .map(|history| history.records.clone())
        .unwrap_or_default();
    let mut paths = std::collections::HashSet::new();
    let mut sanitized = Vec::new();
    for record in records {
        parse::relative(&record.rel_path, false)?;
        if !paths.insert(path_key(&record.rel_path)) {
            return Err(invalid("duplicate generation payload path"));
        }
        if record
            .rel_path
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(ASCMHL_DIR_NAME) || part == "_koalacopy_reports")
        {
            return Err(invalid("generation payload includes managed artifacts"));
        }
        let mut record = record.clone();
        record
            .hashes
            .retain(|algorithm, _| *algorithm != HashAlgorithm::Sha256);
        if record.hashes.is_empty() {
            return Err(unsupported("no ASC MHL supported media digest; calculate xxh128/md5/xxh3/xxh64 in addition to SHA256"));
        }
        if record
            .hashes
            .iter()
            .any(|(algorithm, digest)| !parse::digest_valid(*algorithm, digest))
        {
            return Err(invalid("empty/malformed generation digest"));
        }
        if let Some(previous) = old.get(&record.rel_path) {
            if previous.size_bytes != record.size_bytes
                || !previous
                    .hashes
                    .keys()
                    .any(|key| record.hashes.contains_key(key))
                || previous.hashes.iter().any(|(key, value)| {
                    record
                        .hashes
                        .get(key)
                        .is_some_and(|new| !new.eq_ignore_ascii_case(value))
                })
            {
                return Err(invalid(format!(
                    "generation does not match original media history: {}",
                    record.rel_path
                )));
            }
        }
        sanitized.push(record);
    }
    if sanitized.is_empty() {
        return Err(invalid("cannot publish an empty generation"));
    }
    if let Some(recovered) = recovered {
        if sanitized.iter().all(|file| {
            old.get(&file.rel_path).is_some_and(|old| {
                old.size_bytes == file.size_bytes
                    && file.hashes.iter().all(|(key, value)| {
                        old.hashes
                            .get(key)
                            .is_some_and(|old| old.eq_ignore_ascii_case(value))
                    })
            })
        }) {
            return Ok(recovered);
        }
    }
    let mut entries = history
        .as_ref()
        .map(|history| history.chain.clone())
        .unwrap_or_default();
    let next = entries.len() as u32 + 1;
    let folder_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            unsupported("ASC MHL publication requires a named UTF-8 media root folder")
        })?;
    let name = format!(
        "{next:04}_{folder_name}_{}.mhl",
        Utc::now().format("%Y-%m-%d_%H%M%SZ")
    );
    let raw = generation_xml(&sanitized, &old, creator)?;
    parse::manifest(&raw)?;
    entries.push(ChainEntry {
        sequence_nr: next,
        file_name: name.clone(),
        c4_or_xxh64: parse::c4(&raw),
    });
    let mut manifests = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let bytes = if index + 1 == next as usize {
            raw.as_slice()
        } else {
            history.as_ref().unwrap().raw_manifests[index].as_slice()
        };
        let path = folder.join(&entry.file_name);
        let temporary = if path.try_exists()? {
            if parse::c4(&parse::read_xml(&path)?) != entry.c4_or_xxh64 {
                return Err(invalid(
                    "existing generation file conflicts with imported history",
                ));
            }
            None
        } else {
            Some(stage(&folder, bytes, Some(fault))?)
        };
        manifests.push(StagedManifest {
            entry,
            temporary_identity: temporary
                .as_ref()
                .map(|temp| serde_json::to_string(&temp.identity))
                .transpose()?,
            temporary: temporary.map(|temp| temp.name),
        });
    }
    let previous_chain_c4 = if folder.join(ASCMHL_CHAIN_FILE).try_exists()? {
        Some(parse::c4(&parse::read_xml(
            &folder.join(ASCMHL_CHAIN_FILE),
        )?))
    } else {
        None
    };
    let journal = Journal {
        version: 1,
        previous_chain_c4,
        manifests,
    };
    validate_plan(&journal, &folder)?;
    let temp = stage(&folder, &serde_json::to_vec(&journal)?, None)?;
    publish_new(&folder, &temp.name, JOURNAL, &temp.identity)?;
    let result = recover_pending(&folder, fault)?
        .ok_or_else(|| invalid("publication journal disappeared"))?;
    load_history(target)?;
    Ok(result)
}
