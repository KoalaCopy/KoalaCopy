use super::*;
use koalacopy_hash::hash_bytes;
use std::sync::atomic::{AtomicBool, Ordering};

fn records() -> Vec<MhlFileRecord> {
    vec![MhlFileRecord {
        rel_path: "clip.bin".into(),
        size_bytes: 5,
        mtime_unix_secs: 1_700_000_000,
        hashes: hash_bytes(
            b"media",
            &[
                HashAlgorithm::Xxh3,
                HashAlgorithm::Xxh64,
                HashAlgorithm::Xxh128,
                HashAlgorithm::Md5,
                HashAlgorithm::Sha256,
            ],
        )
        .unwrap(),
    }]
}
fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("clip.bin"), b"media").unwrap();
    root
}
fn create(root: &Path) -> PathBuf {
    write_or_append_generation(None, root, &records(), &MhlCreatorInfo::default()).unwrap()
}
fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &target.join(item.file_name()))
        } else {
            fs::copy(item.path(), target.join(item.file_name())).unwrap();
        }
    }
}
fn official() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/official-flat")
}
fn replace_manifest(root: &Path, transform: impl FnOnce(String) -> String) {
    let folder = root.join(ASCMHL_DIR_NAME);
    let chain_path = folder.join(ASCMHL_CHAIN_FILE);
    let mut chain = parse_chain_file(&chain_path).unwrap();
    let last = chain.last_mut().unwrap();
    let path = folder.join(&last.file_name);
    let bytes = transform(fs::read_to_string(&path).unwrap()).into_bytes();
    fs::write(&path, &bytes).unwrap();
    last.c4_or_xxh64 = parse::c4(&bytes);
    fs::write(chain_path, publish::chain_xml(&chain).unwrap()).unwrap();
}

#[test]
fn official_reference_flat_history_directory_hashes_and_media_verify() {
    let info = inspect_source_mhl(&official()).unwrap();
    assert_eq!(info.status, MhlInspectionStatus::Valid);
    assert_eq!(info.scope, "complete_directory");
    assert_eq!(info.current_file_count, 3);
    assert!(verify_directory_against_mhl(&official())
        .unwrap()
        .is_valid());
}
#[test]
fn c4_matches_official_chain_raw_manifest() {
    let root = official();
    let entry = parse_chain_file(&root.join("ascmhl/ascmhl_chain.xml"))
        .unwrap()
        .remove(0);
    assert_eq!(
        parse::c4(&fs::read(root.join("ascmhl").join(entry.file_name)).unwrap()),
        entry.c4_or_xxh64
    );
}
#[test]
fn standard_generation_roundtrip_and_inherited_multigeneration() {
    let first = fixture();
    create(first.path());
    create(first.path());
    let second = fixture();
    write_or_append_generation(
        Some(first.path()),
        second.path(),
        &records(),
        &MhlCreatorInfo::default(),
    )
    .unwrap();
    let report = verify_directory_against_mhl(second.path()).unwrap();
    assert!(report.is_valid());
    assert_eq!(report.chain_generations, 3);
    let path = second.path().join("ascmhl").join(report.manifest_file);
    let xml = fs::read_to_string(path).unwrap();
    assert!(!xml.contains("<sha256"));
    assert!(xml.contains("<xxh128"));
}
#[test]
fn source_invalid_or_unsupported_is_never_treated_as_absent() {
    let source = fixture();
    fs::create_dir(source.path().join("ascmhl")).unwrap();
    fs::write(source.path().join("ascmhl/ascmhl_chain.xml"), "not XML").unwrap();
    let target = fixture();
    assert!(write_or_append_generation(
        Some(source.path()),
        target.path(),
        &records(),
        &MhlCreatorInfo::default()
    )
    .is_err());
    assert!(!target.path().join("ascmhl").exists());
    assert!(inspect_source_mhl(source.path()).is_err());
}
#[test]
fn absent_single_file_and_ordinary_ascmhl_file_are_supported() {
    let root = fixture();
    assert_eq!(
        inspect_source_mhl(root.path()).unwrap().status,
        MhlInspectionStatus::Absent
    );
    assert_eq!(
        inspect_source_mhl(&root.path().join("clip.bin"))
            .unwrap()
            .scope,
        "single_file"
    );
    fs::write(root.path().join("ascmhl"), b"ordinary file").unwrap();
    assert_eq!(
        inspect_source_mhl(root.path()).unwrap().status,
        MhlInspectionStatus::Absent
    );
    let absent = verify_directory_against_mhl(root.path()).unwrap_err();
    assert_eq!(absent.inspection_status(), MhlInspectionStatus::Absent);
}
#[test]
fn nested_history_and_legacy_xxh64_chain_are_explicitly_unsupported() {
    let root = fixture();
    fs::create_dir_all(root.path().join("nested/ascmhl")).unwrap();
    assert!(matches!(
        inspect_source_mhl(root.path()),
        Err(MhlError::Unsupported(_))
    ));
    let root = fixture();
    create(root.path());
    let chain = root.path().join("ascmhl/ascmhl_chain.xml");
    let raw = fs::read_to_string(&chain)
        .unwrap()
        .replace("<c4>", "<xxh64>")
        .replace("</c4>", "</xxh64>");
    fs::write(chain, raw).unwrap();
    assert!(matches!(
        inspect_source_mhl(root.path()),
        Err(MhlError::Unsupported(_))
    ));
}
#[test]
fn every_generation_digest_and_sequence_is_checked() {
    let root = fixture();
    let old = create(root.path());
    create(root.path());
    fs::write(&old, b"tampered history").unwrap();
    assert!(inspect_source_mhl(root.path()).is_err());
    let root = fixture();
    create(root.path());
    let chain = root.path().join("ascmhl/ascmhl_chain.xml");
    fs::write(
        &chain,
        fs::read_to_string(&chain)
            .unwrap()
            .replace("sequencenr=\"1\"", "sequencenr=\"2\""),
    )
    .unwrap();
    assert!(parse_chain_file(&chain).is_err());
}
#[test]
fn current_missing_changed_and_unrecorded_files_cannot_pass() {
    let root = tempfile::tempdir().unwrap();
    copy_tree(&official(), root.path());
    fs::write(root.path().join("untracked.bin"), b"new").unwrap();
    let report = verify_directory_against_mhl(root.path()).unwrap();
    assert!(!report.is_valid());
    assert!(report
        .mismatches
        .iter()
        .any(|m| m.reason.contains("no required")));
    fs::remove_file(root.path().join("Sidecar.txt")).unwrap();
    assert!(!verify_directory_against_mhl(root.path())
        .unwrap()
        .is_valid());
    let other = fixture();
    create(other.path());
    fs::write(other.path().join("clip.bin"), b"wrong").unwrap();
    assert!(!verify_directory_against_mhl(other.path())
        .unwrap()
        .is_valid());
}

#[test]
fn source_metadata_validation_does_not_verify_same_size_media_changes() {
    let root = fixture();
    create(root.path());
    fs::write(root.path().join("clip.bin"), b"wrong").unwrap();

    validate_source_mhl_metadata(root.path()).unwrap();
    let report = verify_directory_against_mhl(root.path()).unwrap();
    assert!(!report.is_valid());
    assert!(report
        .mismatches
        .iter()
        .any(|mismatch| mismatch.reason.contains("differs from recorded original digest")));
}

#[test]
fn source_metadata_validation_rejects_missing_resized_and_non_file_records() {
    for change in ["missing", "resized", "directory"] {
        let root = fixture();
        create(root.path());
        let file = root.path().join("clip.bin");
        match change {
            "resized" => fs::write(&file, b"longer media").unwrap(),
            _ => {
                fs::remove_file(&file).unwrap();
                if change == "directory" {
                    fs::create_dir(&file).unwrap();
                }
            }
        }

        // Adding a source still only prechecks the manifest structure/chain.
        assert_eq!(
            inspect_source_mhl(root.path()).unwrap().status,
            MhlInspectionStatus::Valid
        );
        let error = validate_source_mhl_metadata(root.path()).unwrap_err();
        assert!(matches!(error, MhlError::Invalid(_)), "{change}: {error}");
        assert!(error.to_string().contains("clip.bin"), "{change}: {error}");
    }
}

#[test]
fn source_metadata_validation_checks_complete_scope_but_allows_tracked_extras() {
    let absent = fixture();
    validate_source_mhl_metadata(absent.path()).unwrap();

    let tracked = fixture();
    create(tracked.path());
    fs::write(tracked.path().join("extra.bin"), b"new").unwrap();
    validate_source_mhl_metadata(tracked.path()).unwrap();

    let complete = tempfile::tempdir().unwrap();
    copy_tree(&official(), complete.path());
    fs::write(complete.path().join(".DS_Store"), b"ignored").unwrap();
    validate_source_mhl_metadata(complete.path()).unwrap();
    fs::write(complete.path().join("extra.bin"), b"new").unwrap();
    let error = validate_source_mhl_metadata(complete.path()).unwrap_err();
    assert!(matches!(error, MhlError::Invalid(_)));
    assert!(error.to_string().contains("no required history record: extra.bin"));
}

#[cfg(windows)]
#[test]
fn source_metadata_validation_rejects_unreadable_tracked_files() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = fixture();
    create(root.path());
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.path().join("clip.bin"))
        .unwrap();
    let error = validate_source_mhl_metadata(root.path()).unwrap_err();
    assert!(matches!(error, MhlError::Invalid(_)));
    assert!(error.to_string().contains("missing/unreadable current file clip.bin"));
}

#[test]
fn empty_unknown_algorithm_and_rename_are_rejected() {
    for (old, new) in [
        ("<xxh3 ", "<mystery "),
        (
            "<hashes>",
            "<hashes><hash><path size=\"0\">empty.bin</path></hash>",
        ),
        ("</hash>", "<previousPath>before.bin</previousPath></hash>"),
    ] {
        let root = fixture();
        create(root.path());
        replace_manifest(root.path(), |xml| {
            xml.replace(old, new).replace(
                "</xxh3>",
                if old == "<xxh3 " {
                    "</mystery>"
                } else {
                    "</xxh3>"
                },
            )
        });
        assert!(inspect_source_mhl(root.path()).is_err());
    }
}
#[test]
fn no_common_algorithm_between_generations_is_not_invented() {
    let root = fixture();
    let mut first = records();
    first[0].hashes.retain(|a, _| *a == HashAlgorithm::Md5);
    write_or_append_generation(None, root.path(), &first, &MhlCreatorInfo::default()).unwrap();
    let mut next = records();
    next[0].hashes.retain(|a, _| *a == HashAlgorithm::Xxh3);
    assert!(
        write_or_append_generation(None, root.path(), &next, &MhlCreatorInfo::default()).is_err()
    );
    assert_eq!(
        load_latest_generation_records(root.path())
            .unwrap()
            .unwrap()
            .0,
        1
    );
}
#[test]
fn malformed_metadata_attributes_text_and_cardinality_are_rejected() {
    for (old, new) in [
        ("<creatorinfo>", "<creatorinfo>bad mixed text"),
        ("<ignore>", "<ignore>bad mixed text"),
        ("<process>", "<process unknown=\"yes\">"),
        ("</tool>", "</tool><hostname>duplicate</hostname>"),
        (
            "</creatorinfo>",
            "<comment>x</comment><comment>y</comment></creatorinfo>",
        ),
        ("size=\"5\"", "size=\"NaN\""),
    ] {
        let root = fixture();
        create(root.path());
        replace_manifest(root.path(), |xml| xml.replace(old, new));
        assert!(inspect_source_mhl(root.path()).is_err(), "{new}");
    }
}
#[test]
fn empty_digest_unknown_attributes_and_chain_dates_are_rejected() {
    let root = fixture();
    create(root.path());
    let chain = root.path().join("ascmhl/ascmhl_chain.xml");
    let xml = fs::read_to_string(&chain).unwrap();
    for text in [
        xml.replace("<c4>", "<c4 action=\"unknown\">"),
        xml.replace("<c4>", "<c4 hashdate=\"bad-date\">"),
    ] {
        fs::write(&chain, text).unwrap();
        assert!(parse_chain_file(&chain).is_err());
    }
    let root = fixture();
    create(root.path());
    let hash = records()[0].hashes[&HashAlgorithm::Xxh3].clone();
    replace_manifest(root.path(), |xml| xml.replace(&hash, ""));
    assert!(inspect_source_mhl(root.path()).is_err());
}
#[test]
fn paths_cannot_escape_via_parent_absolute_ads_alias_or_chain_reference() {
    for path in [
        "../outside.bin",
        "/absolute",
        "C:/absolute",
        "clip.bin:stream",
        "a/../b",
        "a\\b",
        "NUL",
        "file.",
    ] {
        let root = fixture();
        create(root.path());
        replace_manifest(root.path(), |xml| xml.replace("clip.bin", path));
        assert!(inspect_source_mhl(root.path()).is_err(), "{path}");
    }
    let root = fixture();
    create(root.path());
    let chain = root.path().join("ascmhl/ascmhl_chain.xml");
    fs::write(
        &chain,
        fs::read_to_string(&chain)
            .unwrap()
            .replace("<path>", "<path>../"),
    )
    .unwrap();
    assert!(parse_chain_file(&chain).is_err());
}
#[test]
fn empty_xml_and_empty_chain_cannot_claim_verification() {
    let root = fixture();
    fs::create_dir(root.path().join("ascmhl")).unwrap();
    fs::write(
        root.path().join("ascmhl/ascmhl_chain.xml"),
        "<ascmhldirectory xmlns=\"urn:ASC:MHL:DIRECTORY:v2.0\"/>",
    )
    .unwrap();
    assert!(verify_directory_against_mhl(root.path()).is_err());
}
#[test]
fn generated_reports_have_explicit_standard_ignore_and_do_not_break_history() {
    let root = fixture();
    let manifest = create(root.path());
    let xml = fs::read_to_string(manifest).unwrap();
    assert!(xml.contains("<pattern>_koalacopy_reports/</pattern>"));
    fs::create_dir(root.path().join("_koalacopy_reports")).unwrap();
    fs::write(root.path().join("_koalacopy_reports/result.html"), "report").unwrap();
    assert!(verify_directory_against_mhl(root.path())
        .unwrap()
        .is_valid());
}
#[test]
fn first_observation_without_original_action_cannot_establish_baseline() {
    let root = fixture();
    create(root.path());
    replace_manifest(root.path(), |xml| {
        xml.replace("action=\"original\"", "action=\"verified\"")
    });
    assert!(matches!(
        inspect_source_mhl(root.path()),
        Err(MhlError::Unsupported(_))
    ));
}
#[test]
fn each_new_algorithm_requires_its_own_original_observation() {
    let root = fixture();
    create(root.path());
    replace_manifest(root.path(), |xml| {
        xml.replace("<md5 action=\"original\"", "<md5 action=\"verified\"")
    });
    assert!(matches!(
        inspect_source_mhl(root.path()),
        Err(MhlError::Unsupported(_))
    ));
    let root = fixture();
    let mut first = records();
    first[0]
        .hashes
        .retain(|algorithm, _| *algorithm == HashAlgorithm::Md5);
    write_or_append_generation(None, root.path(), &first, &MhlCreatorInfo::default()).unwrap();
    create(root.path());
    assert!(verify_directory_against_mhl(root.path())
        .unwrap()
        .is_valid());
    replace_manifest(root.path(), |xml| {
        xml.replace("<xxh128 action=\"original\"", "<xxh128 action=\"verified\"")
    });
    assert!(matches!(
        inspect_source_mhl(root.path()),
        Err(MhlError::Unsupported(_))
    ));
}
#[test]
fn latest_ignore_cannot_silently_delete_tracked_media() {
    let root = fixture();
    let mut files = records();
    files[0].rel_path = "Thumbs.db".into();
    fs::rename(root.path().join("clip.bin"), root.path().join("Thumbs.db")).unwrap();
    write_or_append_generation(None, root.path(), &files, &MhlCreatorInfo::default()).unwrap();
    assert!(verify_directory_against_mhl(root.path())
        .unwrap()
        .is_valid());
    replace_manifest(root.path(), |xml| {
        xml.replace("<ignore>", "<ignore><pattern>Thumbs.db</pattern>")
    });
    assert!(matches!(
        inspect_source_mhl(root.path()),
        Err(MhlError::Unsupported(_))
    ));
}
#[test]
fn sha256_only_cannot_publish_or_replace_previous_chain() {
    let root = fixture();
    create(root.path());
    let chain = root.path().join("ascmhl/ascmhl_chain.xml");
    let old = fs::read(&chain).unwrap();
    let mut files = records();
    files[0]
        .hashes
        .retain(|algorithm, _| *algorithm == HashAlgorithm::Sha256);
    assert!(matches!(
        write_or_append_generation(None, root.path(), &files, &MhlCreatorInfo::default()),
        Err(MhlError::Unsupported(_))
    ));
    assert_eq!(fs::read(chain).unwrap(), old);
}
#[test]
fn generation_filename_uses_real_folder_and_standard_utc_timestamp() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("Camera Card_A");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("clip.bin"), b"media").unwrap();
    let manifest = create(&folder);
    let name = manifest.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("0001_Camera Card_A_"));
    assert_eq!(name.rsplit('_').next().unwrap().len(), 11);
    let chain = folder.join("ascmhl/ascmhl_chain.xml");
    let xml = fs::read_to_string(&chain)
        .unwrap()
        .replace("Z.mhl", ".123456Z.mhl");
    fs::write(&chain, xml).unwrap();
    assert!(parse_chain_file(&chain).is_err());
}

struct FailOnce {
    stage: MhlPublicationStage,
    fired: AtomicBool,
}
impl MhlPublicationFault for FailOnce {
    fn at_stage(&self, stage: MhlPublicationStage) -> std::io::Result<()> {
        if stage == self.stage && !self.fired.swap(true, Ordering::SeqCst) {
            return Err(std::io::Error::other("injected publication interruption"));
        }
        Ok(())
    }
}
#[test]
fn interrupted_publication_preserves_old_chain_and_retries_recoverably() {
    for stage in [
        MhlPublicationStage::BeforeManifestSync,
        MhlPublicationStage::AfterManifestPublish,
        MhlPublicationStage::BeforeChainPublish,
        MhlPublicationStage::AfterChainPublish,
    ] {
        let root = fixture();
        create(root.path());
        let old = fs::read(root.path().join("ascmhl/ascmhl_chain.xml")).unwrap();
        let fault = FailOnce {
            stage,
            fired: AtomicBool::new(false),
        };
        assert!(write_or_append_generation_with_fault(
            None,
            root.path(),
            &records(),
            &MhlCreatorInfo::default(),
            &fault
        )
        .is_err());
        assert!(verify_directory_against_mhl(root.path())
            .unwrap()
            .is_valid());
        if stage != MhlPublicationStage::AfterChainPublish {
            assert_eq!(
                fs::read(root.path().join("ascmhl/ascmhl_chain.xml")).unwrap(),
                old
            );
        }
        create(root.path());
        assert_eq!(inspect_source_mhl(root.path()).unwrap().generation_count, 2);
        assert!(verify_directory_against_mhl(root.path())
            .unwrap()
            .is_valid());
    }
}
#[test]
fn recovery_handles_process_death_between_old_chain_move_and_new_publication() {
    let root = fixture();
    create(root.path());
    let fault = FailOnce {
        stage: MhlPublicationStage::BeforeChainPublish,
        fired: AtomicBool::new(false),
    };
    assert!(write_or_append_generation_with_fault(
        None,
        root.path(),
        &records(),
        &MhlCreatorInfo::default(),
        &fault
    )
    .is_err());
    let folder = root.path().join("ascmhl");
    let recovery = folder.join(".koalacopy.test.1.recovery");
    fs::rename(folder.join("ascmhl_chain.xml"), &recovery).unwrap();
    let old = fs::read(&recovery).unwrap();
    create(root.path());
    assert_eq!(inspect_source_mhl(root.path()).unwrap().generation_count, 2);
    assert_eq!(fs::read(recovery).unwrap(), old);
}
#[test]
fn foreign_chain_after_interruption_is_never_overwritten() {
    let root = fixture();
    create(root.path());
    let fault = FailOnce {
        stage: MhlPublicationStage::BeforeChainPublish,
        fired: AtomicBool::new(false),
    };
    assert!(write_or_append_generation_with_fault(
        None,
        root.path(),
        &records(),
        &MhlCreatorInfo::default(),
        &fault
    )
    .is_err());
    let chain = root.path().join("ascmhl/ascmhl_chain.xml");
    fs::write(&chain, b"foreign replacement").unwrap();
    assert!(
        write_or_append_generation(None, root.path(), &records(), &MhlCreatorInfo::default())
            .is_err()
    );
    assert_eq!(fs::read(chain).unwrap(), b"foreign replacement");
}
#[test]
fn journal_with_existing_final_cannot_escape_via_temporary_cleanup() {
    let root = fixture();
    create(root.path());
    let fault = FailOnce {
        stage: MhlPublicationStage::AfterManifestPublish,
        fired: AtomicBool::new(false),
    };
    assert!(write_or_append_generation_with_fault(
        None,
        root.path(),
        &records(),
        &MhlCreatorInfo::default(),
        &fault
    )
    .is_err());
    let folder = root.path().join("ascmhl");
    let journal_path = folder.join(".koalacopy_pending.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    let last = journal["manifests"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap();
    let published = folder.join(last["entry"]["file_name"].as_str().unwrap());
    let external = root.path().join("original-source.mhl");
    let original = fs::read(published).unwrap();
    fs::write(&external, &original).unwrap();
    last["temporary"] = "../original-source.mhl".into();
    last["temporary_identity"] = serde_json::to_string(&capture_file_identity(&external).unwrap())
        .unwrap()
        .into();
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    assert!(
        write_or_append_generation(None, root.path(), &records(), &MhlCreatorInfo::default())
            .is_err()
    );
    assert_eq!(fs::read(external).unwrap(), original);
    assert_eq!(inspect_source_mhl(root.path()).unwrap().generation_count, 1);
}
#[test]
fn staged_file_replacement_with_equal_bytes_is_not_owned() {
    let root = fixture();
    create(root.path());
    let fault = FailOnce {
        stage: MhlPublicationStage::BeforeChainPublish,
        fired: AtomicBool::new(false),
    };
    assert!(write_or_append_generation_with_fault(
        None,
        root.path(),
        &records(),
        &MhlCreatorInfo::default(),
        &fault
    )
    .is_err());
    let folder = root.path().join("ascmhl");
    let journal_path = folder.join(".koalacopy_pending.json");
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    let last = journal["manifests"].as_array().unwrap().last().unwrap();
    let temporary = folder.join(last["temporary"].as_str().unwrap());
    let original = fs::read(folder.join(last["entry"]["file_name"].as_str().unwrap())).unwrap();
    fs::write(&temporary, &original).unwrap();
    assert!(
        write_or_append_generation(None, root.path(), &records(), &MhlCreatorInfo::default())
            .is_err()
    );
    assert_eq!(fs::read(temporary).unwrap(), original);
}
