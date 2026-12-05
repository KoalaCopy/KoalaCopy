use koalacopy_hash::{hash_bytes, HashAlgorithm};
use koalacopy_mhl::*;
use std::{fs, path::PathBuf};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().collect::<Vec<_>>();
    let root = PathBuf::from(args.get(2).ok_or("usage: interop generate|verify ROOT")?);
    if args.get(1).map(String::as_str) == Some("generate") {
        fs::create_dir_all(&root)?;
        fs::write(root.join("clip.bin"), b"interoperable media")?;
        let records = vec![MhlFileRecord {
            rel_path: "clip.bin".into(),
            size_bytes: 19,
            mtime_unix_secs: 1700000000,
            hashes: hash_bytes(
                b"interoperable media",
                &[
                    HashAlgorithm::Md5,
                    HashAlgorithm::Xxh128,
                    HashAlgorithm::Xxh3,
                    HashAlgorithm::Xxh64,
                    HashAlgorithm::Sha256,
                ],
            )?,
        }];
        write_or_append_generation(None, &root, &records, &MhlCreatorInfo::default())?;
        write_or_append_generation(None, &root, &records, &MhlCreatorInfo::default())?;
        fs::create_dir_all(root.join("_koalacopy_reports"))?;
        fs::write(root.join("_koalacopy_reports/result.html"), "generated report")?;
    }
    let report = verify_directory_against_mhl(&root)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !report.is_valid() {
        return Err("strict verification failed".into());
    }
    Ok(())
}
