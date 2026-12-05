# ASC MHL validation provenance and acceptance boundary

Recorded on 2026-12-05. This is a supported, fail-closed ASC MHL profile, not a claim of complete ASC MHL feature support or commercial certification.

## Normative and reference inputs

| Input | Immutable source / identity |
| --- | --- |
| ASC MHL specification v1.0 (XML namespaces/schema v2.0) | [Specification PDF](https://raw.githubusercontent.com/ascmitc/mhl-specification/54b7eea3059f15bd7330b86d9e1e268eb2dcf039/Specification/ASCMHL_Specification_v1.0.pdf), repository commit `54b7eea3059f15bd7330b86d9e1e268eb2dcf039`, PDF SHA256 `ce26c75585822bbe4449a05b3cb75b6889ee07f1a3fc1b6b76bd73208966e873` |
| Official ASC reference implementation | [ascmitc/mhl](https://github.com/ascmitc/mhl/tree/0fb61f1e4c7c1c3ff422449aa6f091ce0d3b7687), commit `0fb61f1e4c7c1c3ff422449aa6f091ce0d3b7687`, package version `1.2` |
| Vendored schemas | `xsd/ASCMHL.xsd` and `xsd/ASCMHLDirectory.xsd`, copied as raw Git blobs from that reference commit's `xsd/` directory; upstream license in `xsd/ASC-LICENSE.md` |
| Vendored official flat history | `official-flat/`, byte-for-byte files from reference commit path `examples/scenarios/Output/scenario_01/travel_01/A002R2EC/`; creator says `ascmhl.py` / `0.3 alpha`. This contains three tiny synthetic media/sidecar fixtures, not real camera footage or a commercial export. |
| Python test dependencies | `reference-requirements.lock`; reference package installed separately from the exact pinned Git checkout. Validation used Python 3.12.14. |

`SHA256SUMS.json` pins every vendored fixture, schema, license, lockfile and this document. The harness verifies these hashes, the checkout's exact commit, installed package version, and installed module's location before testing. No live network schema resolution is allowed.

## Executed interoperability checks

Run `cargo test -p koalacopy-mhl`, then, from the repository root with the pinned reference environment:

```powershell
target/mhl-reference-venv/Scripts/python.exe crates/koalacopy-mhl/tests/interop.py target/mhl-reference crates/koalacopy-mhl/tests/interop-results.json
```

For a fresh environment, clone `https://github.com/ascmitc/mhl.git`, check out the exact reference commit above, create a Python environment, install `-r crates/koalacopy-mhl/tests/fixtures/reference-requirements.lock`, then install the checked-out reference with `pip install --no-deps -e <checkout>`. Supply that checkout path to the harness. Pip resolves the reference project's isolated build backend; build-time tooling is not included in the frozen runtime dependencies.

The harness validates 12 XML documents against the pinned schemas (including repeated validation after append), rejects four deliberately malformed XSD mutations, and performs these independent checks:

- KoalaCopy writes two generations with standard media digests and C4 chain references; the official reference verifies the payload and accepts declared report exclusions.
- A changed-media negative control makes the official verifier return failure.
- The official reference appends a third generation to KoalaCopy's history; KoalaCopy validates all three generations, directory hashes and current media.
- The official reference independently creates a two-generation history containing a nested media directory; KoalaCopy verifies it.
- The vendored official flat history validates with both XSD and Rust checks.

The latest machine-readable result is `../interop-results.json`. The Rust suite separately covers old-generation and chain tampering, malformed/empty hashes, sequence and unsafe path failures, unsupported features, missing/changed media, metadata exclusions, source rejection, interrupted publication, foreign replacements and hostile recovery journals.

## Supported profile and explicit rejections

- Every referenced generation is read and its raw bytes checked against a standard C4 (SHA-512/base58) chain digest. Sequence numbers, schema ordering/cardinality, recognized attributes/text and safe relative filenames are checked. Manifest names use the specified `sequence_folder_YYYY-MM-DD_HHMMSSZ.mhl` convention.
- Current media records accumulate across all generations. Conflicting historical size/digests, missing shared comparison algorithms and initial observations without an original hash are rejected. Recorded files remain required; absence never silently means deletion. The latest generation's explicit ignore policy applies.
- Media hashes supported by this profile are MD5, XXH128, XXH3 and XXH64. C4 and SHA1 as media hashes, nested histories, rename/previousPath, flatten/reference/user-metadata structures, failed historical observations and arbitrary ignore/deletion patterns are explicitly `unsupported`. A nested media folder with one root history is supported.
- SHA256 is not an algorithm in the pinned ASC XSD. KoalaCopy retains SHA256 in transfer evidence but writes only standard supported media digests to ASC XML. SHA256-only publication is rejected. The transfer engine also computes XXH128 whenever MHL generation is enabled; no checksum is invented or relabelled.
- A history with validated root directory hashes has `complete_directory` scope; file-only histories have `tracked_files` scope. A successful tracked-file verification alone is not proof of complete source coverage. Actual missing/changed tracked media fails verification. Empty histories or zero checked files cannot pass.
- `_koalacopy_reports/` and supported OS housekeeping names are declared in standard `<ignore><pattern>` elements. The verifier does not silently bypass reports through a private parser rule. An explicitly tracked housekeeping filename is not excluded by the generator.
- A regular file named `ascmhl` is ordinary data, and selecting an individual source file yields `absent` history. An actual nested `ascmhl` directory is `unsupported`, including when no root history exists.

## Publication and recovery boundary

Generation content is staged with `create_new`, flushed and physically synchronized before a chain commit. Existing manifests are immutable. A guarded, identity-checked journal records the planned chain and exact staged file identities; a process lease prevents simultaneous publishers. Canonical chain replacement uses the VFS guarded commit and preserves the previous chain on interruption. A known journal can recover even if a process dies between moving the old chain aside and publishing the new chain.

Private `.koalacopy.*` staging/recovery/completed-journal files and the publication lock may remain inside `ascmhl`; they are implementation recovery artifacts, not history generations and are never interpreted as media checksum evidence. The official reference interoperability checks accept the resulting directory; XSD validation applies to manifest and chain XML, not arbitrary directory contents. Uncertain residual files are retained rather than deleted based on matching bytes. This is a documented implementation extension, not a new normative ASC MHL file type.

Tests inject failures around synchronization, manifest publication and chain publication, and construct the two-step replacement interruption. They also prove an altered journal cannot delete an external same-content file or take ownership of a replacement temporary file. These are software/process-interruption tests; sudden power loss, USB disconnect, physical media faults and every filesystem's durability behavior are not accepted by these results.

## Legacy and commercial acceptance remain open

Earlier KoalaCopy builds wrote nonstandard XXH64 **chain references**. These are `unsupported` under this strict version, on either the source or destination. Media/job evidence remains readable, but this release does not silently convert or endorse the old chain. Do not delete old history to make a source appear MHL-free. A future migration must preserve the old chain separately, reread and verify the actual media, produce an independent standard history, and record the legacy-to-new relationship for audit. That migration is not implemented or accepted here.

Pomfort's official [MediaVerify first steps](https://kb.pomfort.com/mediaverify/getting-started/first-steps/) links to its [sample download](https://pomfort.com/mediaverify/download-sample-dataset/). The tested source asset was [MediaVerify-Sample-Dataset.zip](https://download.pomfort.com/MediaVerify-Sample-Dataset.zip), SHA256 `eac8f5154bceaaf3ce742ceb2ec47ebfbacb0250ca7b0b0b789ab7aebb598e9d`. Its manifests identify `ascmhl` version `1.0.3`, not Silverstack. It includes nested histories and structured creator metadata outside this supported profile. It is not counted as a Silverstack export roundtrip and is not vendored here.

No provenance-verified real Silverstack or licensed OffShoot Pro export was available for this acceptance run. [OffShoot's trial documentation](https://docs.hedge.video/general/trials) describes obscured checksums, which are unsuitable for independent verification; no license controls were bypassed. Real Silverstack and OffShoot Pro bidirectional exports therefore remain **not accepted**, explicitly recorded in `interop-results.json`.
