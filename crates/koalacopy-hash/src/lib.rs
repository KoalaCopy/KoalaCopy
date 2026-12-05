use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;
use xxhash_rust::xxh3::Xxh3;
use xxhash_rust::xxh64::Xxh64;

#[derive(Debug, Error)]
pub enum HashError {
    #[error("unsupported hash algorithm: '{0}' (supported: xxh3, xxh64, xxh128, md5, sha256)")]
    UnsupportedAlgorithm(String),
    #[error("at least one hash algorithm must be specified")]
    EmptyAlgorithmList,
}

/// Supported copy-verification algorithms. ASC MHL exports use only the subset
/// allowed by the pinned official schema; SHA-256 remains in local reports.
#[derive(
    Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum HashAlgorithm {
    /// 64-bit XXH3 (ultra-fast SIMD non-cryptographic checksum, modern default)
    #[default]
    #[serde(alias = "xxh3_64")]
    Xxh3,
    /// 64-bit classic xxHash (widely supported across Silverstack, OffShoot, ShotPut Pro)
    Xxh64,
    /// 128-bit XXH3 variant
    Xxh128,
    /// Legacy 128-bit MD5 checksum
    Md5,
    /// Cryptographic 256-bit SHA-2 checksum
    Sha256,
}

impl HashAlgorithm {
    /// Stable algorithm label; the MHL writer separately checks schema support.
    pub const fn as_mhl_tag(&self) -> &'static str {
        match self {
            Self::Xxh3 => "xxh3",
            Self::Xxh64 => "xxh64",
            Self::Xxh128 => "xxh128",
            Self::Md5 => "md5",
            Self::Sha256 => "sha256",
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Xxh3 => "XXH3 (64-bit)",
            Self::Xxh64 => "xxHash64",
            Self::Xxh128 => "XXH3 (128-bit)",
            Self::Md5 => "MD5",
            Self::Sha256 => "SHA-256",
        }
    }
}

impl fmt::Display for HashAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_mhl_tag())
    }
}

impl FromStr for HashAlgorithm {
    type Err = HashError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "xxh3" | "xxh3-64" | "xxh3_64" => Ok(Self::Xxh3),
            "xxh64" | "xxhash64" | "xxhash" => Ok(Self::Xxh64),
            "xxh128" | "xxh3-128" | "xxh3_128" => Ok(Self::Xxh128),
            "md5" => Ok(Self::Md5),
            "sha256" | "sha-256" => Ok(Self::Sha256),
            other => Err(HashError::UnsupportedAlgorithm(other.to_string())),
        }
    }
}

/// Map of computed lowercase hexadecimal digests keyed by algorithm.
pub type HashDigestMap = BTreeMap<HashAlgorithm, String>;

/// Single-pass streaming multi-hasher so a file stream can compute e.g. `XXH3 + MD5`
/// simultaneously without reading bytes twice.
pub struct MultiHasher {
    // Both XXH3 digest widths use the same streaming state. Finalization is
    // read-only, so ingest each chunk once even when both outputs are requested.
    xxh3: Option<Box<Xxh3>>,
    emit_xxh3_64: bool,
    emit_xxh128: bool,
    xxh64: Option<Xxh64>,
    md5: Option<Md5>,
    sha256: Option<Sha256>,
}

impl MultiHasher {
    pub fn new(algorithms: &[HashAlgorithm]) -> Result<Self, HashError> {
        if algorithms.is_empty() {
            return Err(HashError::EmptyAlgorithmList);
        }

        let emit_xxh3_64 = algorithms.contains(&HashAlgorithm::Xxh3);
        let emit_xxh128 = algorithms.contains(&HashAlgorithm::Xxh128);
        let mut hasher = Self {
            xxh3: (emit_xxh3_64 || emit_xxh128).then(|| Box::new(Xxh3::new())),
            emit_xxh3_64,
            emit_xxh128,
            xxh64: None,
            md5: None,
            sha256: None,
        };

        for alg in algorithms {
            match alg {
                HashAlgorithm::Xxh3 | HashAlgorithm::Xxh128 => {}
                HashAlgorithm::Xxh64 => hasher.xxh64 = Some(Xxh64::new(0)),
                HashAlgorithm::Md5 => hasher.md5 = Some(Md5::new()),
                HashAlgorithm::Sha256 => hasher.sha256 = Some(Sha256::new()),
            }
        }

        Ok(hasher)
    }

    #[inline]
    pub fn update(&mut self, chunk: &[u8]) {
        if let Some(h) = self.xxh3.as_mut() {
            h.update(chunk);
        }
        if let Some(h) = self.xxh64.as_mut() {
            h.update(chunk);
        }
        if let Some(h) = self.md5.as_mut() {
            h.update(chunk);
        }
        if let Some(h) = self.sha256.as_mut() {
            h.update(chunk);
        }
    }

    pub fn finalize(self) -> HashDigestMap {
        let mut out = BTreeMap::new();
        if let Some(h) = self.xxh3 {
            if self.emit_xxh3_64 {
                out.insert(HashAlgorithm::Xxh3, format!("{:016x}", h.digest()));
            }
            if self.emit_xxh128 {
                out.insert(HashAlgorithm::Xxh128, format!("{:032x}", h.digest128()));
            }
        }
        if let Some(h) = self.xxh64 {
            out.insert(HashAlgorithm::Xxh64, format!("{:016x}", h.digest()));
        }
        if let Some(h) = self.md5 {
            out.insert(HashAlgorithm::Md5, hex::encode(h.finalize()));
        }
        if let Some(h) = self.sha256 {
            out.insert(HashAlgorithm::Sha256, hex::encode(h.finalize()));
        }
        out
    }
}

/// Convenience helper for hashing an in-memory byte slice.
pub fn hash_bytes(data: &[u8], algorithms: &[HashAlgorithm]) -> Result<HashDigestMap, HashError> {
    let mut hasher = MultiHasher::new(algorithms)?;
    hasher.update(data);
    Ok(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_all_supported_digests_in_single_pass() {
        let payload = b"koalacopy zero-bit-error camera offload";
        let algs = [
            HashAlgorithm::Xxh3,
            HashAlgorithm::Xxh64,
            HashAlgorithm::Xxh128,
            HashAlgorithm::Md5,
            HashAlgorithm::Sha256,
        ];

        let mut streaming = MultiHasher::new(&algs).unwrap();
        streaming.update(&payload[..10]);
        streaming.update(&payload[10..]);
        let digests = streaming.finalize();

        let one_shot = hash_bytes(payload, &algs).unwrap();
        assert_eq!(digests, one_shot);
        assert_eq!(digests[&HashAlgorithm::Xxh3].len(), 16);
        assert_eq!(digests[&HashAlgorithm::Xxh64].len(), 16);
        assert_eq!(digests[&HashAlgorithm::Xxh128].len(), 32);
        assert_eq!(digests[&HashAlgorithm::Md5].len(), 32);
        assert_eq!(digests[&HashAlgorithm::Sha256].len(), 64);
    }

    #[test]
    fn matches_standard_md5_and_sha256_vectors() {
        let digests = hash_bytes(b"abc", &[HashAlgorithm::Md5, HashAlgorithm::Sha256]).unwrap();
        assert_eq!(
            digests[&HashAlgorithm::Md5],
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            digests[&HashAlgorithm::Sha256],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn shared_xxh3_state_matches_upstream_standard_vectors() {
        // Unseeded reference vectors and input sequence from xxHash v0.8.3:
        // https://github.com/Cyan4973/xxHash/blob/v0.8.3/cli/xsum_sanity_check.c
        // These cover short-input specializations and the long streaming path.
        let vectors = [
            (0, "2d06800538d394c2", "99aa06d3014798d86001c324468d497f"),
            (1, "c44bdff4074eecdb", "a6cd5e9392000f6ac44bdff4074eecdb"),
            (6, "27b56a84cd2d7325", "082afe0b8162d12a3e7039bdda43cfc6"),
            (12, "a713daf0dfbb77e7", "6e3efd8fc7802b18061a192713f69ad9"),
            (24, "a3fe70bf9d3510eb", "0ce966e4678d37611e7044d28b1b901d"),
            (48, "397da259ecba1f11", "a002ac4e5478227ef942219aed80f67b"),
            (403, "cdeb804d65c6dea4", "1b6de21e332dd73dcdeb804d65c6dea4"),
        ];
        let mut generator = 2_654_435_761u64;
        let payload: Vec<u8> = (0..403)
            .map(|_| {
                let value = (generator >> 56) as u8;
                generator = generator.wrapping_mul(11_400_714_785_074_694_797);
                value
            })
            .collect();
        for (len, expected64, expected128) in vectors {
            for chunk_size in [1, 7, 64, 403] {
                let mut hasher =
                    MultiHasher::new(&[HashAlgorithm::Xxh3, HashAlgorithm::Xxh128]).unwrap();
                for chunk in payload[..len].chunks(chunk_size) {
                    hasher.update(chunk);
                }
                let actual = hasher.finalize();
                assert_eq!(actual[&HashAlgorithm::Xxh3], expected64, "length {len}");
                assert_eq!(actual[&HashAlgorithm::Xxh128], expected128, "length {len}");
            }
        }
    }

    #[test]
    fn xxh3_outputs_match_independent_one_shot_across_stream_boundaries() {
        let payload: Vec<u8> = (0..65_537)
            .map(|index| ((index * 131 + index / 251) % 256) as u8)
            .collect();
        for len in [
            0, 1, 3, 4, 8, 9, 16, 17, 32, 33, 64, 65, 96, 97, 128, 129, 240, 241, 255, 256, 257,
            1024, 1025, 4095, 4096, 4097, 65_537,
        ] {
            let data = &payload[..len];
            let expected64 = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(data));
            let expected128 = format!("{:032x}", xxhash_rust::xxh3::xxh3_128(data));
            for algorithms in [
                vec![HashAlgorithm::Xxh3],
                vec![HashAlgorithm::Xxh128],
                vec![HashAlgorithm::Xxh3, HashAlgorithm::Xxh128],
            ] {
                for chunk_size in [1, 7, 64, 255, 1024, 65_537] {
                    let mut hasher = MultiHasher::new(&algorithms).unwrap();
                    hasher.update(&[]);
                    for chunk in data.chunks(chunk_size) {
                        hasher.update(chunk);
                    }
                    hasher.update(&[]);
                    let actual = hasher.finalize();
                    assert_eq!(actual.len(), algorithms.len());
                    if algorithms.contains(&HashAlgorithm::Xxh3) {
                        assert_eq!(actual[&HashAlgorithm::Xxh3], expected64, "length {len}");
                    }
                    if algorithms.contains(&HashAlgorithm::Xxh128) {
                        assert_eq!(actual[&HashAlgorithm::Xxh128], expected128, "length {len}");
                    }
                }
            }
        }
    }

    #[test]
    fn algorithm_selection_and_duplicate_requests_keep_existing_contract() {
        let algorithms = [
            HashAlgorithm::Xxh128,
            HashAlgorithm::Xxh3,
            HashAlgorithm::Xxh128,
            HashAlgorithm::Xxh64,
            HashAlgorithm::Md5,
            HashAlgorithm::Sha256,
            HashAlgorithm::Xxh3,
        ];
        let data = b"algorithm selection must not add or omit evidence";
        let combined = hash_bytes(data, &algorithms).unwrap();
        assert_eq!(combined.len(), 5);
        for algorithm in algorithms {
            let only = hash_bytes(data, &[algorithm]).unwrap();
            assert_eq!(only.len(), 1);
            assert_eq!(combined[&algorithm], only[&algorithm]);
        }
        assert!(matches!(
            MultiHasher::new(&[]),
            Err(HashError::EmptyAlgorithmList)
        ));
    }
}
