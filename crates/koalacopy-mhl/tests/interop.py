"""Pinned ASC XSD + reference-tool interoperability, with network-free schema resolution.
Run with the reference virtualenv's Python after installing the pinned ASC checkout.
The reference checkout path is supplied explicitly; provenance is asserted, never inferred.
"""
from pathlib import Path
import hashlib, importlib.metadata, json, shutil, subprocess, sys, tempfile
import ascmhl
from lxml import etree

ROOT = Path(__file__).resolve().parents[3]
FIXTURES = Path(__file__).resolve().parent / "fixtures"
REFERENCE = Path(sys.argv[1]).resolve()
COMMIT = "0fb61f1e4c7c1c3ff422449aa6f091ce0d3b7687"
actual = subprocess.check_output(["git", "-C", str(REFERENCE), "rev-parse", "HEAD"], text=True).strip()
assert actual == COMMIT, actual
assert importlib.metadata.version("ascmhl") == "1.2"
assert Path(ascmhl.__file__).resolve().is_relative_to(REFERENCE)
for relative, expected in json.loads((FIXTURES / "SHA256SUMS.json").read_text()).items():
    assert hashlib.sha256((FIXTURES / relative).read_bytes()).hexdigest() == expected, relative

class PinnedSchema(etree.Resolver):
    def resolve(self, url, public_id, context):
        if url.endswith("ASCMHL.xsd"):
            return self.resolve_filename(str(FIXTURES / "xsd" / "ASCMHL.xsd"), context)
        return None

parser = etree.XMLParser(no_network=True)
parser.resolvers.add(PinnedSchema())
schemas = {"mhl": etree.XMLSchema(etree.parse(str(FIXTURES / "xsd" / "ASCMHL.xsd"), parser)),
           "chain": etree.XMLSchema(etree.parse(str(FIXTURES / "xsd" / "ASCMHLDirectory.xsd"), parser))}
checked = 0
def xsd(root):
    global checked
    for path in root.rglob("*"):
        if path.suffix == ".mhl" or path.name == "ascmhl_chain.xml":
            schemas["chain" if path.name == "ascmhl_chain.xml" else "mhl"].assertValid(etree.parse(str(path), parser))
            checked += 1

def run(*args):
    command = [str(arg) for arg in args]
    result = subprocess.run(command, cwd=ROOT, text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError(f"{command}\n{result.stdout}\n{result.stderr}")
    return result.stdout

exe = Path(sys.executable).parent
tool = exe / ("ascmhl.exe" if sys.platform == "win32" else "ascmhl")
debug = exe / ("ascmhl-debug.exe" if sys.platform == "win32" else "ascmhl-debug")
with tempfile.TemporaryDirectory(prefix="koalacopy-mhl-interop-") as temporary:
    base = Path(temporary)
    generated = base / "generated"
    run("cargo", "run", "-q", "-p", "koalacopy-mhl", "--example", "interop", "--", "generate", generated)
    xsd(generated)
    print(run(debug, "verify", generated))
    payload = generated / "clip.bin"
    original = payload.read_bytes()
    payload.write_bytes(b"changed payload")
    negative = subprocess.run([str(debug), "verify", str(generated)], cwd=ROOT, text=True, capture_output=True)
    assert negative.returncode != 0, "Reference negative control must reject changed media"
    payload.write_bytes(original)
    # Reference appends to KoalaCopy's history, then KoalaCopy revalidates the new chain and directory hashes.
    print(run(tool, "create", "-h", "xxh128", generated))
    xsd(generated)
    generated_report = json.loads(run("cargo", "run", "-q", "-p", "koalacopy-mhl", "--example", "interop", "--", "verify", generated))
    assert generated_report["strict_validation_passed"]
    assert generated_report["chain_generations"] == 3
    # Independently initialize and append a second official history, then validate from Rust.
    official = base / "reference-generated"
    official.mkdir()
    (official / "clip.bin").write_bytes(b"official reference payload")
    (official / "nested").mkdir()
    (official / "nested" / "sidecar.txt").write_bytes(b"companion metadata")
    run(tool, "create", "-h", "xxh64", official)
    run(tool, "create", "-h", "xxh64", official)
    xsd(official)
    official_report = json.loads(run("cargo", "run", "-q", "-p", "koalacopy-mhl", "--example", "interop", "--", "verify", official))
    assert official_report["strict_validation_passed"] and official_report["chain_generations"] == 2
    xsd(FIXTURES / "official-flat")
    # The XSD also rejects the malformed recognized structures targeted by Rust adversarial tests.
    valid = next(generated.joinpath("ascmhl").glob("*.mhl")).read_bytes()
    rejected = 0
    for old, new in [(b"<creatorinfo>", b"<creatorinfo>mixed"), (b"<ignore>", b"<ignore>mixed"),
                     (b"<process>", b'<process unexpected="yes">'),
                     (b"</creatorinfo>", b"<comment>x</comment><comment>y</comment></creatorinfo>")]:
        assert not schemas["mhl"].validate(etree.fromstring(valid.replace(old, new), parser))
        rejected += 1
    result = {"reference_commit": COMMIT, "reference_version": "1.2", "xsd_documents_validated": checked,
                      "xsd_invalid_mutations_rejected": rejected, "koalacopy_to_reference": "passed",
                      "reference_to_koalacopy": "passed", "reference_append_roundtrip": "passed",
                      "reference_changed_media_negative_control": "rejected",
                      "offshoot_pro_real_export": "not_accepted_no_licensed_export_fixture",
                      "silverstack_real_export": "not_accepted_no_provenance_verified_export_fixture"}
    if len(sys.argv) > 2:
        Path(sys.argv[2]).write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))
