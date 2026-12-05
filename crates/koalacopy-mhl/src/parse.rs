use super::*;
use chrono::DateTime;
use koalacopy_hash::hash_bytes;
use quick_xml::{events::Event, name::ResolveResult, NsReader};
use sha2::{Digest, Sha512};
use std::collections::{BTreeSet, HashSet};
use std::io::Read;

const MANIFEST_NS: &str = "urn:ASC:MHL:v2.0";
const CHAIN_NS: &str = "urn:ASC:MHL:DIRECTORY:v2.0";
const BASE58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
pub(crate) const STANDARD_IGNORES: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    ".Spotlight-V100",
    ".Trashes",
    ".fseventsd",
    ".TemporaryItems",
    "System Volume Information",
    "$RECYCLE.BIN",
    "._*",
    "ascmhl",
    "ascmhl/",
    "_koalacopy_reports",
    "_koalacopy_reports/",
];
pub(crate) fn ignore_matches(pattern: &str, name: &str) -> bool {
    if pattern == "._*" {
        name.starts_with("._")
    } else {
        pattern.trim_end_matches('/') == name
    }
}
pub(crate) fn c4(bytes: &[u8]) -> String {
    let mut number = Sha512::digest(bytes).to_vec();
    let mut encoded = Vec::new();
    while number.iter().any(|byte| *byte != 0) {
        let mut remainder = 0u32;
        for byte in &mut number {
            let value = (remainder << 8) + *byte as u32;
            *byte = (value / 58) as u8;
            remainder = value % 58;
        }
        encoded.push(BASE58[remainder as usize]);
    }
    while encoded.len() < 88 {
        encoded.push(b'1');
    }
    encoded.reverse();
    format!("c4{}", String::from_utf8(encoded).unwrap())
}
pub(crate) fn read_xml(path: &Path) -> Result<Vec<u8>, MhlError> {
    reject_link_components(path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1);
    }
    let mut file = options.open(path)?;
    let before = koalacopy_vfs::capture_open_file_identity(&file)?;
    if !file.metadata()?.is_file() || before.len > 64 * 1024 * 1024 {
        return Err(invalid("manifest is not a regular file or exceeds 64 MiB"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if before != koalacopy_vfs::capture_open_file_identity(&file)?
        || before != capture_file_identity(path)?
    {
        return Err(invalid("manifest changed during reading"));
    }
    Ok(bytes)
}

#[derive(Debug)]
struct Node {
    name: String,
    ns: String,
    attrs: BTreeMap<String, String>,
    text: String,
    children: Vec<Node>,
}
fn xml(bytes: &[u8]) -> Result<Node, MhlError> {
    let mut reader = NsReader::from_reader(bytes);
    let mut stack: Vec<Node> = Vec::new();
    let mut root = None;
    let mut count = 0usize;
    loop {
        let (namespace, event) = reader.read_resolved_event()?;
        let ns = match namespace {
            ResolveResult::Bound(value) => String::from_utf8(value.as_ref().to_vec())?,
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(_) => return Err(invalid("unbound XML namespace prefix")),
        };
        match event {
            Event::Start(ref element) | Event::Empty(ref element) => {
                count += 1;
                if count > 1_000_000 || stack.len() > 32 {
                    return Err(invalid("XML complexity limit exceeded"));
                }
                let mut attrs = BTreeMap::new();
                for attribute in element.attributes() {
                    let attribute = attribute.map_err(|e| invalid(e.to_string()))?;
                    let name = String::from_utf8(attribute.key.as_ref().to_vec())?;
                    if name == "xmlns" || name.starts_with("xmlns:") {
                        continue;
                    }
                    if name == "xsi:schemaLocation" || name == "xsi:noNamespaceSchemaLocation" {
                        continue;
                    }
                    let value = attribute
                        .decode_and_unescape_value(reader.decoder())
                        .map_err(|e| invalid(e.to_string()))?
                        .into_owned();
                    if attrs.insert(name, value).is_some() {
                        return Err(invalid("duplicate XML attribute"));
                    }
                }
                let node = Node {
                    name: String::from_utf8(element.local_name().as_ref().to_vec())?,
                    ns,
                    attrs,
                    text: String::new(),
                    children: Vec::new(),
                };
                if matches!(event, Event::Empty(_)) {
                    attach(node, &mut stack, &mut root)?
                } else {
                    stack.push(node);
                }
            }
            Event::End(_) => {
                let node = stack.pop().ok_or_else(|| invalid("unbalanced XML"))?;
                attach(node, &mut stack, &mut root)?;
            }
            Event::Text(text) => {
                let text = text.unescape().map_err(|e| invalid(e.to_string()))?;
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(&text)
                } else if !text.trim().is_empty() {
                    return Err(invalid("text outside XML root"));
                }
            }
            Event::CData(text) => {
                let node = stack
                    .last_mut()
                    .ok_or_else(|| invalid("CDATA outside XML root"))?;
                node.text
                    .push_str(&String::from_utf8(text.into_inner().to_vec())?);
            }
            Event::DocType(_) => return Err(unsupported("DTD/entity declarations")),
            Event::PI(_) => return Err(unsupported("XML processing instructions")),
            Event::Eof => break,
            Event::Decl(_) | Event::Comment(_) => {}
        }
    }
    if !stack.is_empty() {
        return Err(invalid("truncated XML document"));
    }
    root.ok_or_else(|| invalid("empty XML document"))
}
fn attach(node: Node, stack: &mut [Node], root: &mut Option<Node>) -> Result<(), MhlError> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node)
    } else if root.replace(node).is_some() {
        return Err(invalid("multiple XML root elements"));
    }
    Ok(())
}
fn namespace(node: &Node, expected: &str) -> Result<(), MhlError> {
    if node.ns != expected {
        return Err(unsupported(format!(
            "namespace '{}' on {}",
            node.ns, node.name
        )));
    }
    for child in &node.children {
        namespace(child, expected)?;
    }
    Ok(())
}
fn attrs(node: &Node, allowed: &[&str]) -> Result<(), MhlError> {
    for name in node.attrs.keys() {
        if !allowed.contains(&name.as_str()) {
            return Err(unsupported(format!(
                "attribute '{}' on {}",
                name, node.name
            )));
        }
    }
    Ok(())
}
fn leaf(node: &Node) -> Result<&str, MhlError> {
    if !node.children.is_empty() {
        return Err(unsupported(format!("nested content in {}", node.name)));
    }
    Ok(node.text.as_str())
}
fn children<'a>(node: &'a Node, allowed: &[&str]) -> Result<(), MhlError> {
    if !node.text.trim().is_empty() {
        return Err(invalid(format!("mixed content in {}", node.name)));
    }
    let mut previous = 0;
    let mut first = true;
    let mut names = HashSet::new();
    for child in &node.children {
        let rank = allowed
            .iter()
            .position(|name| *name == child.name)
            .ok_or_else(|| unsupported(format!("element '{}' in {}", child.name, node.name)))?;
        if !first && rank < previous {
            return Err(invalid(format!("out-of-order element {}", child.name)));
        }
        first = false;
        previous = rank;
        if !names.insert(&child.name) {
            return Err(invalid(format!("duplicate element {}", child.name)));
        }
    }
    Ok(())
}
fn required<'a>(node: &'a Node, name: &str) -> Result<&'a Node, MhlError> {
    node.children
        .iter()
        .find(|child| child.name == name)
        .ok_or_else(|| invalid(format!("missing {} in {}", name, node.name)))
}
fn date(value: &str) -> Result<i64, MhlError> {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.timestamp())
        .map_err(|e| invalid(format!("invalid dateTime: {e}")))
}
pub(crate) fn relative(value: &str, basename: bool) -> Result<(), MhlError> {
    if value.is_empty()
        || value.starts_with('/')
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(|c| c.is_control())
        || basename && value.contains('/')
    {
        return Err(invalid(format!("unsafe relative path: {value:?}")));
    }
    for segment in value.split('/') {
        let stem = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || segment.chars().any(|c| "<>\"|?*".contains(c))
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.len() == 4
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(invalid(format!(
                "unsafe or aliased relative component: {segment:?}"
            )));
        }
    }
    Ok(())
}
fn c4_valid(value: &str) -> bool {
    value.len() == 90
        && value.starts_with("c4")
        && value.as_bytes()[2..]
            .iter()
            .all(|byte| BASE58.contains(byte))
}
pub(crate) fn chain(bytes: &[u8]) -> Result<Vec<ChainEntry>, MhlError> {
    let root = xml(bytes)?;
    namespace(&root, CHAIN_NS)?;
    attrs(&root, &[])?;
    if root.name != "ascmhldirectory" || !root.text.trim().is_empty() {
        return Err(invalid("expected ascmhldirectory root"));
    }
    if root.children.is_empty() {
        return Err(invalid("empty chain"));
    }
    let mut result = Vec::new();
    let mut names = HashSet::new();
    for node in &root.children {
        if node.name != "hashlist" {
            return Err(unsupported(format!("chain element {}", node.name)));
        }
        attrs(node, &["sequencenr"])?;
        if node.children.iter().any(|child| child.name == "xxh64") {
            return Err(unsupported(
                "legacy KoalaCopy xxh64 chain references; standard ASC MHL requires C4",
            ));
        }
        children(node, &["path", "c4"])?;
        let sequence = node
            .attrs
            .get("sequencenr")
            .ok_or_else(|| invalid("missing sequence number"))?
            .parse::<u32>()
            .map_err(|_| invalid("invalid sequence number"))?;
        if sequence != result.len() as u32 + 1 {
            return Err(invalid(
                "chain sequence must be contiguous, unique, and start at 1",
            ));
        }
        let path = required(node, "path")?;
        attrs(path, &[])?;
        let name = leaf(path)?.to_string();
        relative(&name, true)?;
        if !name.ends_with(".mhl")
            || !name.starts_with(&format!("{sequence:04}_"))
            || !names.insert(path_key(&name))
        {
            return Err(invalid("invalid or duplicate generation file name"));
        }
        let mut filename_parts = name.trim_end_matches(".mhl").rsplitn(3, '_');
        let time = filename_parts.next().unwrap_or("");
        let day = filename_parts.next().unwrap_or("");
        let folder = filename_parts.next().unwrap_or("");
        if time.len() != 7
            || chrono::NaiveTime::parse_from_str(time, "%H%M%SZ").is_err()
            || day.len() != 10
            || chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").is_err()
            || folder.len() <= format!("{sequence:04}_").len()
        {
            return Err(invalid("generation filename does not follow ASC sequence_folder_YYYY-MM-DD_HHMMSSZ.mhl convention"));
        }
        let digest = required(node, "c4")?;
        attrs(digest, &["action", "hashdate", "structure"])?;
        if let Some(action) = digest.attrs.get("action") {
            if !["original", "verified", "failed"].contains(&action.as_str()) {
                return Err(invalid("invalid chain hash action"));
            }
            if action == "failed" {
                return Err(unsupported("failed chain reference observation"));
            }
        }
        if let Some(value) = digest.attrs.get("hashdate") {
            date(value)?;
        }
        if digest.attrs.contains_key("structure") {
            return Err(unsupported("chain structure attribute semantics"));
        }
        let digest = leaf(digest)?.trim().to_string();
        if !c4_valid(&digest) {
            return Err(invalid("empty or malformed C4 chain digest"));
        }
        result.push(ChainEntry {
            sequence_nr: sequence,
            file_name: name,
            c4_or_xxh64: digest,
        });
    }
    Ok(result)
}
fn algorithm(name: &str) -> Result<HashAlgorithm, MhlError> {
    match name {
        "md5" => Ok(HashAlgorithm::Md5),
        "xxh128" => Ok(HashAlgorithm::Xxh128),
        "xxh3" => Ok(HashAlgorithm::Xxh3),
        "xxh64" => Ok(HashAlgorithm::Xxh64),
        other => Err(unsupported(format!(
            "hash algorithm {other}; this profile supports md5/xxh128/xxh3/xxh64 for media"
        ))),
    }
}
pub(crate) fn digest_valid(algorithm: HashAlgorithm, value: &str) -> bool {
    let len = match algorithm {
        HashAlgorithm::Md5 | HashAlgorithm::Xxh128 => 32,
        HashAlgorithm::Xxh3 | HashAlgorithm::Xxh64 => 16,
        HashAlgorithm::Sha256 => 64,
    };
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
fn digest_node(node: &Node) -> Result<(HashAlgorithm, String), MhlError> {
    attrs(node, &["action", "hashdate"])?;
    if let Some(action) = node.attrs.get("action") {
        if action == "failed" {
            return Err(unsupported("history contains a failed hash observation"));
        }
        if action != "original" && action != "verified" {
            return Err(invalid("unknown hash action"));
        }
    }
    if let Some(value) = node.attrs.get("hashdate") {
        date(value)?;
    }
    let algorithm = algorithm(&node.name)?;
    let digest = leaf(node)?.trim();
    if !digest_valid(algorithm, digest) {
        return Err(invalid(format!("empty or malformed {} digest", node.name)));
    }
    Ok((algorithm, digest.to_ascii_lowercase()))
}
fn hash_container(node: &Node) -> Result<HashDigestMap, MhlError> {
    attrs(node, &[])?;
    children(node, &["c4", "md5", "sha1", "xxh128", "xxh3", "xxh64"])?;
    let mut hashes = HashDigestMap::new();
    for child in &node.children {
        let (a, d) = digest_node(child)?;
        hashes.insert(a, d);
    }
    if hashes.is_empty() {
        return Err(unsupported("directory hash without a supported digest"));
    }
    Ok(hashes)
}
#[derive(Clone)]
pub(crate) struct DirectoryHashes {
    pub content: HashDigestMap,
    pub structure: HashDigestMap,
}
fn directory_hash(node: &Node, with_path: bool) -> Result<DirectoryHashes, MhlError> {
    attrs(node, &[])?;
    if with_path {
        children(node, &["path", "content", "structure"])?
    } else {
        children(node, &["content", "structure"])?
    }
    let content = hash_container(required(node, "content")?)?;
    let structure = hash_container(required(node, "structure")?)?;
    if content.keys().collect::<Vec<_>>() != structure.keys().collect::<Vec<_>>() {
        return Err(invalid("directory content/structure algorithms differ"));
    }
    Ok(DirectoryHashes { content, structure })
}
pub(crate) struct Manifest {
    pub files: Vec<MhlFileRecord>,
    pub directories: BTreeMap<String, DirectoryHashes>,
    pub root_hash: Option<DirectoryHashes>,
    pub ignores: Vec<String>,
    pub original_hashes: HashSet<(String, HashAlgorithm)>,
}
pub(crate) fn manifest(bytes: &[u8]) -> Result<Manifest, MhlError> {
    let root = xml(bytes)?;
    namespace(&root, MANIFEST_NS)?;
    attrs(&root, &["version"])?;
    if root.name != "hashlist" || root.attrs.get("version").map(String::as_str) != Some("2.0") {
        return Err(unsupported("expected ASC MHL hashlist version 2.0"));
    }
    children(&root, &["creatorinfo", "processinfo", "hashes"])?;
    let creator = required(&root, "creatorinfo")?;
    attrs(creator, &[])?;
    if !creator.text.trim().is_empty() {
        return Err(invalid("mixed creatorinfo content"));
    }
    let mut phase = 0;
    for node in &creator.children {
        let rank = match node.name.as_str() {
            "creationdate" => 0,
            "hostname" => 1,
            "tool" => 2,
            "author" => 3,
            "location" => 4,
            "comment" => 5,
            _ => return Err(unsupported(format!("creatorinfo element {}", node.name))),
        };
        if rank < phase {
            return Err(invalid("creatorinfo elements out of XSD order"));
        }
        phase = rank;
        attrs(
            node,
            match node.name.as_str() {
                "tool" => &["version"],
                "author" => &["email", "phone", "role"],
                _ => &[],
            },
        )?;
        leaf(node)?;
    }
    for name in ["creationdate", "hostname", "tool"] {
        if creator
            .children
            .iter()
            .filter(|node| node.name == name)
            .count()
            != 1
        {
            return Err(invalid(format!("creatorinfo must contain one {name}")));
        }
    }
    for name in ["location", "comment"] {
        if creator
            .children
            .iter()
            .filter(|node| node.name == name)
            .count()
            > 1
        {
            return Err(invalid(format!("duplicate creatorinfo {name}")));
        }
    }
    for author in creator.children.iter().filter(|node| node.name == "author") {
        if let Some(email) = author.attrs.get("email") {
            if !email.split_once('@').is_some_and(|(user, host)| {
                !user.is_empty()
                    && !host.contains('@')
                    && host
                        .split_once('.')
                        .is_some_and(|(start, end)| !start.is_empty() && !end.is_empty())
            }) {
                return Err(invalid("invalid author email"));
            }
        }
    }
    date(leaf(required(creator, "creationdate")?)?)?;
    let process = required(&root, "processinfo")?;
    attrs(process, &[])?;
    children(process, &["process", "roothash", "ignore"])?;
    let process_element = required(process, "process")?;
    attrs(process_element, &[])?;
    let process_name = leaf(process_element)?;
    if !matches!(process_name, "in-place" | "transfer") {
        return Err(unsupported(format!("process type {process_name}")));
    }
    let root_hash = process
        .children
        .iter()
        .find(|node| node.name == "roothash")
        .map(|node| directory_hash(node, false))
        .transpose()?;
    let mut ignores = Vec::new();
    if let Some(ignore) = process.children.iter().find(|node| node.name == "ignore") {
        attrs(ignore, &[])?;
        if !ignore.text.trim().is_empty() || ignore.children.is_empty() {
            return Err(invalid("mixed or empty ignore content"));
        }
        for pattern in &ignore.children {
            if pattern.name != "pattern" {
                return Err(unsupported("ignore structure"));
            }
            attrs(pattern, &[])?;
            let value = leaf(pattern)?;
            if !STANDARD_IGNORES.contains(&value) {
                return Err(unsupported(format!("ignore pattern semantics: {value}")));
            }
            ignores.push(value.to_string());
        }
    }
    let mut files = Vec::new();
    let mut directories = BTreeMap::new();
    let mut paths = HashSet::new();
    let mut original_hashes = HashSet::new();
    let hashes = required(&root, "hashes")?;
    attrs(hashes, &[])?;
    if !hashes.text.trim().is_empty() {
        return Err(invalid("mixed hashes content"));
    }
    for node in &hashes.children {
        if node.name != "hash" && node.name != "directoryhash" {
            return Err(unsupported(format!("hashes element {}", node.name)));
        }
        let path = required(node, "path")?;
        attrs(
            path,
            if node.name == "hash" {
                &["size", "creationdate", "lastmodificationdate"]
            } else {
                &["creationdate", "lastmodificationdate"]
            },
        )?;
        let relative_path = leaf(path)?.to_string();
        relative(&relative_path, false)?;
        if relative_path
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(ASCMHL_DIR_NAME))
        {
            return Err(unsupported(
                "manifest payload refers to managed/nested history",
            ));
        }
        if !paths.insert(path_key(&relative_path)) {
            return Err(invalid("duplicate or aliased manifest path"));
        }
        for key in ["creationdate", "lastmodificationdate"] {
            if let Some(value) = path.attrs.get(key) {
                date(value)?;
            }
        }
        if node.name == "directoryhash" {
            directories.insert(relative_path, directory_hash(node, true)?);
            continue;
        }
        attrs(node, &[])?;
        children(
            node,
            &["path", "c4", "md5", "sha1", "xxh128", "xxh3", "xxh64"],
        )?;
        let size = path
            .attrs
            .get("size")
            .ok_or_else(|| unsupported("file record without a declared size"))?
            .parse::<u64>()
            .map_err(|_| invalid("invalid file size"))?;
        let mut digests = HashDigestMap::new();
        for child in node.children.iter().skip(1) {
            let (a, d) = digest_node(child)?;
            digests.insert(a, d);
            if child.attrs.get("action").map(String::as_str) == Some("original") {
                original_hashes.insert((relative_path.clone(), a));
            }
        }
        if digests.is_empty() {
            return Err(invalid("file record has no supported nonempty digest"));
        }
        files.push(MhlFileRecord {
            rel_path: relative_path,
            size_bytes: size,
            mtime_unix_secs: path
                .attrs
                .get("lastmodificationdate")
                .map(|value| date(value))
                .transpose()?
                .unwrap_or(0),
            hashes: digests,
        });
    }
    if files.is_empty() && directories.is_empty() {
        return Err(invalid("manifest has no verifiable records"));
    }
    Ok(Manifest {
        files,
        directories,
        root_hash,
        ignores,
        original_hashes,
    })
}

fn decode_hex(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
fn hash_list(algorithm: HashAlgorithm, mut hashes: Vec<String>) -> Result<String, MhlError> {
    hashes.sort();
    let bytes = hashes
        .iter()
        .flat_map(|value| decode_hex(value))
        .collect::<Vec<_>>();
    Ok(hash_bytes(&bytes, &[algorithm])?[&algorithm].clone())
}
fn tree_hash(
    path: &str,
    algorithm: HashAlgorithm,
    files: &BTreeMap<String, MhlFileRecord>,
    declared: &BTreeMap<String, DirectoryHashes>,
) -> Result<(String, String), MhlError> {
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    };
    let mut content = Vec::new();
    let mut structure = Vec::new();
    let mut subdirs = BTreeSet::new();
    for (relative, file) in files {
        if let Some(rest) = relative.strip_prefix(&prefix) {
            if let Some((directory, _)) = rest.split_once('/') {
                subdirs.insert(directory.to_string());
            } else {
                let digest = file.hashes.get(&algorithm).ok_or_else(|| {
                    unsupported(format!(
                        "directory {path} needs a common {algorithm} digest for {relative}"
                    ))
                })?;
                content.push(digest.clone());
                let mut bytes = rest.as_bytes().to_vec();
                bytes.extend(decode_hex(digest));
                structure.push(hash_bytes(&bytes, &[algorithm])?[&algorithm].clone());
            }
        }
    }
    for directory in declared.keys() {
        if let Some(rest) = directory.strip_prefix(&prefix) {
            if !rest.is_empty() {
                subdirs.insert(rest.split('/').next().unwrap().to_string());
            }
        }
    }
    for name in subdirs {
        let child = format!("{prefix}{name}");
        let (c, s) = tree_hash(&child, algorithm, files, declared)?;
        content.push(c);
        let mut bytes = name.as_bytes().to_vec();
        bytes.extend(decode_hex(&s));
        structure.push(hash_bytes(&bytes, &[algorithm])?[&algorithm].clone());
    }
    Ok((
        hash_list(algorithm, content)?,
        hash_list(algorithm, structure)?,
    ))
}
pub(crate) fn validate_directory_hashes(
    files: &BTreeMap<String, MhlFileRecord>,
    directories: &BTreeMap<String, DirectoryHashes>,
    root: Option<&DirectoryHashes>,
) -> Result<(), MhlError> {
    for (path, digests) in directories
        .iter()
        .map(|(path, digests)| (path.as_str(), digests))
        .chain(root.map(|hash| ("", hash)))
    {
        for (algorithm, expected) in &digests.content {
            let (content, structure) = tree_hash(path, *algorithm, files, directories)?;
            if &content != expected || digests.structure.get(algorithm) != Some(&structure) {
                return Err(invalid(format!(
                    "directory content/structure digest mismatch at '{path}' ({algorithm})"
                )));
            }
        }
    }
    Ok(())
}
