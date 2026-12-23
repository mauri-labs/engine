#!/usr/bin/env python3
"""Deterministic local packaging for a prebuilt mauri binary.

Usage:
  python qa/mauri-package.py <binary> <rust-target> <output-dir>

Calls sibling mauri-licenses.py into a private tempdir with --target (that script
runs cargo metadata --locked --offline). Builds mauri-<rust-target>.zip with
normalized timestamps and Unix modes, writes a matching .sha256, and verifies
archive contents on disk. Does not download, install, sign, or publish.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

ENGINE = Path(__file__).resolve().parents[1]
LICENSES = Path(__file__).resolve().parent / "mauri-licenses.py"
LICENSE_FILE = ENGINE / "LICENSE"
ZIP_DATE = (1980, 1, 1, 0, 0, 0)
ZIP_CREATE_SYSTEM = 3
MODE_FILE = 0o100644
MODE_EXEC = 0o100755

MH_MAGIC_64 = 0xFEEDFACF
CPU_TYPE_X86_64 = 0x01000007
CPU_TYPE_ARM64 = 0x0100000C
IMAGE_FILE_MACHINE_AMD64 = 0x8664
IMAGE_FILE_MACHINE_ARM64 = 0xAA64
EM_X86_64 = 62
EM_AARCH64 = 183

MANAGED_SIDE_FILES = (
    "LICENSE",
    "README.txt",
    "THIRD_PARTY.txt",
    "dependencies.json",
)


class TargetSpec:
    __slots__ = ("triple", "kind", "machine", "exe_name", "executable")

    def __init__(
        self,
        triple: str,
        kind: str,
        machine: int,
        exe_name: str,
        executable: bool,
    ) -> None:
        self.triple = triple
        self.kind = kind
        self.machine = machine
        self.exe_name = exe_name
        self.executable = executable


TARGET_SPECS: dict[str, TargetSpec] = {
    "aarch64-apple-darwin": TargetSpec(
        "aarch64-apple-darwin", "macho", CPU_TYPE_ARM64, "mauri", True
    ),
    "x86_64-apple-darwin": TargetSpec(
        "x86_64-apple-darwin", "macho", CPU_TYPE_X86_64, "mauri", True
    ),
    "x86_64-pc-windows-gnu": TargetSpec(
        "x86_64-pc-windows-gnu", "pe", IMAGE_FILE_MACHINE_AMD64, "mauri.exe", False
    ),
    "x86_64-pc-windows-msvc": TargetSpec(
        "x86_64-pc-windows-msvc", "pe", IMAGE_FILE_MACHINE_AMD64, "mauri.exe", False
    ),
    "aarch64-pc-windows-msvc": TargetSpec(
        "aarch64-pc-windows-msvc", "pe", IMAGE_FILE_MACHINE_ARM64, "mauri.exe", False
    ),
    "x86_64-unknown-linux-gnu": TargetSpec(
        "x86_64-unknown-linux-gnu", "elf", EM_X86_64, "mauri", True
    ),
    "x86_64-unknown-linux-musl": TargetSpec(
        "x86_64-unknown-linux-musl", "elf", EM_X86_64, "mauri", True
    ),
    "aarch64-unknown-linux-gnu": TargetSpec(
        "aarch64-unknown-linux-gnu", "elf", EM_AARCH64, "mauri", True
    ),
    "aarch64-unknown-linux-musl": TargetSpec(
        "aarch64-unknown-linux-musl", "elf", EM_AARCH64, "mauri", True
    ),
}


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def resolve_target(triple: str) -> TargetSpec:
    spec = TARGET_SPECS.get(triple)
    if spec is None:
        known = ", ".join(sorted(TARGET_SPECS))
        raise ValueError(f"Unsupported rust-target {triple!r}; expected one of: {known}")
    return spec


def archive_name_for(triple: str) -> str:
    return f"mauri-{triple}.zip"


def checksum_name_for(triple: str) -> str:
    return f"{archive_name_for(triple)}.sha256"


def assert_member_name(name: str) -> None:
    if not name or name in {".", ".."}:
        raise ValueError(f"Invalid archive member name: {name!r}")
    if "/" in name or "\\" in name or name != Path(name).name:
        raise ValueError(f"Archive member must be a flat file name: {name!r}")
    if name.startswith(".") or ".." in name:
        raise ValueError(f"Refusing hidden or traversal member name: {name!r}")


def assert_managed_output(path: Path, expected_name: str) -> None:
    if path.name != expected_name:
        raise ValueError(f"Managed output name mismatch: {path.name!r} != {expected_name!r}")
    if path.exists() and not path.is_file():
        raise ValueError(f"Refusing to overwrite non-file path: {path}")


def read_u16(data: bytes, offset: int, *, little: bool = True) -> int:
    fmt = "<H" if little else ">H"
    return struct.unpack_from(fmt, data, offset)[0]


def read_u32(data: bytes, offset: int, *, little: bool = True) -> int:
    fmt = "<I" if little else ">I"
    return struct.unpack_from(fmt, data, offset)[0]


def macho_cputype(data: bytes) -> int:
    if len(data) < 8:
        raise ValueError("Mach-O image truncated")
    magic = read_u32(data, 0)
    if magic == MH_MAGIC_64:
        return read_u32(data, 4)
    if magic == 0xCFFAEDFE:
        return read_u32(data, 4, little=False)
    raise ValueError("Expected thin Mach-O 64-bit image (FAT/universal binaries are rejected)")


def pe_machine(data: bytes) -> int:
    if len(data) < 0x40 or data[0:2] != b"MZ":
        raise ValueError("Expected Windows PE image starting with MZ")
    pe_off = read_u32(data, 0x3C)
    if pe_off + 6 > len(data) or data[pe_off : pe_off + 4] != b"PE\0\0":
        raise ValueError("Missing PE signature")
    return read_u16(data, pe_off + 4)


def elf_machine(data: bytes) -> int:
    if len(data) < 20 or data[0:4] != b"\x7fELF":
        raise ValueError("Expected ELF image")
    if data[4] != 2:
        raise ValueError("Expected 64-bit ELF")
    if data[5] not in (1, 2):
        raise ValueError("Invalid ELF endianness")
    little = data[5] == 1
    return read_u16(data, 18, little=little)


def binary_machine(data: bytes, kind: str) -> int:
    if kind == "macho":
        return macho_cputype(data)
    if kind == "pe":
        return pe_machine(data)
    if kind == "elf":
        return elf_machine(data)
    raise ValueError(f"Unknown binary kind: {kind}")


def assert_binary_matches(data: bytes, spec: TargetSpec) -> None:
    if not data:
        raise ValueError("Binary is empty")
    machine = binary_machine(data, spec.kind)
    if machine != spec.machine:
        raise ValueError(
            f"Binary magic for {spec.triple} expected {spec.kind} machine "
            f"0x{spec.machine:x}, found 0x{machine:x}"
        )


def readme_text(triple: str, exe_name: str) -> str:
    cmd = (".\\" if exe_name.endswith(".exe") else "./") + exe_name
    return (
        "mauri\n"
        "\n"
        "Local packaging of the mauri CLI for one Rust target.\n"
        "This archive is not a published release and is not signed with a trusted release identity.\n"
        "\n"
        f"Target: {triple}\n"
        "\n"
        "Contents\n"
        f"- {exe_name}: CLI executable for the named target\n"
        "- LICENSE: Engine SDK license\n"
        "- THIRD_PARTY.txt: third-party license notices\n"
        "- dependencies.json: dependency inventory for license review\n"
        "\n"
        "From a writable directory containing the extracted executable, run\n"
        f"  {cmd} new harbor --lang ts --renderer canvas\n"
        f"  {cmd} validate harbor\n"
        f"  {cmd} build harbor\n"
        f"  {cmd} run harbor\n"
        "Open the printed loopback URL in a browser. Stop with Ctrl+C.\n"
        "For MCP stdio use the absolute executable path with arguments mcp and\n"
        "the absolute project directory. No Node, Bun or Docker is needed.\n"
        "Rust game builds require Engine sources (MAURI_SDK) and Rust tools.\n"
    )


def require_complete_licenses(payload: dict) -> None:
    missing = payload.get("missing_license_files") or []
    if missing:
        raise ValueError(
            "Refusing package with missing license files: " + ", ".join(missing)
        )


def collect_license_outputs(target: str, dest: Path) -> tuple[bytes, bytes, dict]:
    dest.mkdir(parents=True, exist_ok=True)
    subprocess.check_call(
        [sys.executable, str(LICENSES), str(dest), "--target", target],
        cwd=ENGINE,
    )
    dependencies = dest / "dependencies.json"
    third_party = dest / "THIRD_PARTY.txt"
    if not dependencies.is_file() or not third_party.is_file():
        raise ValueError("mauri-licenses.py did not write dependencies.json and THIRD_PARTY.txt")
    deps_bytes = dependencies.read_bytes()
    third_bytes = third_party.read_bytes()
    payload = json.loads(deps_bytes.decode("utf-8"))
    require_complete_licenses(payload)
    return deps_bytes, third_bytes, payload


def build_entries(
    binary_data: bytes,
    spec: TargetSpec,
    license_text: bytes,
    third_party: bytes,
    dependencies: bytes,
) -> dict[str, tuple[bytes, bool]]:
    entries = {
        spec.exe_name: (binary_data, spec.executable),
        "LICENSE": (license_text, False),
        "README.txt": (readme_text(spec.triple, spec.exe_name).encode("utf-8"), False),
        "THIRD_PARTY.txt": (third_party, False),
        "dependencies.json": (dependencies, False),
    }
    for name in entries:
        assert_member_name(name)
    expected = {spec.exe_name, *MANAGED_SIDE_FILES}
    if set(entries) != expected:
        raise ValueError(f"Unexpected archive member set: {sorted(entries)}")
    return entries


def zip_mode(executable: bool) -> int:
    return MODE_EXEC if executable else MODE_FILE


def write_zip(path: Path, entries: dict[str, tuple[bytes, bool]]) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False, prefix=".mauri-package-") as handle:
        tmp = Path(handle.name)
    try:
        with zipfile.ZipFile(tmp, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
            for name, (data, executable) in sorted(entries.items()):
                info = zipfile.ZipInfo(name, ZIP_DATE)
                info.create_system = ZIP_CREATE_SYSTEM
                info.external_attr = zip_mode(executable) << 16
                archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        checksum = digest(tmp.read_bytes())
        tmp.chmod(0o644)
        os.replace(tmp, path)
        return checksum
    finally:
        tmp.unlink(missing_ok=True)


def write_checksum(path: Path, archive_name: str, checksum: str) -> None:
    path.write_text(f"{checksum}  {archive_name}\n", encoding="utf-8", newline="\n")


def verify_on_disk(
    archive_path: Path,
    checksum_path: Path,
    entries: dict[str, tuple[bytes, bool]],
    archive_name: str,
    checksum: str,
) -> None:
    if not archive_path.is_file() or not checksum_path.is_file():
        raise ValueError("Managed archive or checksum missing on disk")
    on_disk = digest(archive_path.read_bytes())
    if on_disk != checksum:
        raise ValueError("Archive digest changed after write")
    recorded = checksum_path.read_text(encoding="utf-8").splitlines()
    if recorded != [f"{checksum}  {archive_name}"]:
        raise ValueError("Checksum file contents do not match archive")
    with zipfile.ZipFile(archive_path) as archive:
        if archive.testzip() is not None:
            raise ValueError("ZIP CRC verification failed")
        names = archive.namelist()
        if len(names) != len(set(names)):
            raise ValueError("ZIP contains duplicate member names")
        if set(names) != set(entries):
            raise ValueError(f"ZIP members mismatch: {sorted(names)} vs {sorted(entries)}")
        for name, (data, executable) in entries.items():
            info = archive.getinfo(name)
            if info.date_time != ZIP_DATE:
                raise ValueError(f"Non-normalized timestamp for {name}")
            if info.create_system != ZIP_CREATE_SYSTEM:
                raise ValueError(f"Unexpected create_system for {name}")
            mode = (info.external_attr >> 16) & 0xFFFF
            if mode != zip_mode(executable):
                raise ValueError(f"Unexpected mode for {name}: {oct(mode)}")
            if archive.read(name) != data:
                raise ValueError(f"ZIP member bytes mismatch for {name}")


def package(binary: Path, target: str, output_dir: Path) -> dict:
    spec = resolve_target(target)
    if not binary.is_file():
        raise ValueError(f"Binary not found: {binary}")
    binary_data = binary.read_bytes()
    assert_binary_matches(binary_data, spec)
    if not LICENSE_FILE.is_file():
        raise ValueError(f"Engine LICENSE missing: {LICENSE_FILE}")

    archive_name = archive_name_for(target)
    checksum_name = checksum_name_for(target)
    assert_member_name(archive_name)
    assert_member_name(checksum_name)

    output_dir.mkdir(parents=True, exist_ok=True)
    archive_path = output_dir / archive_name
    checksum_path = output_dir / checksum_name
    assert_managed_output(archive_path, archive_name)
    assert_managed_output(checksum_path, checksum_name)

    with tempfile.TemporaryDirectory(prefix="mauri-package-") as folder:
        license_dir = Path(folder) / "licenses"
        deps_bytes, third_bytes, payload = collect_license_outputs(target, license_dir)
        entries = build_entries(
            binary_data,
            spec,
            LICENSE_FILE.read_bytes(),
            third_bytes,
            deps_bytes,
        )
        checksum = write_zip(archive_path, entries)
        write_checksum(checksum_path, archive_name, checksum)
        verify_on_disk(archive_path, checksum_path, entries, archive_name, checksum)

    return {
        "archive": archive_name,
        "sha256": checksum,
        "target": target,
        "executable": spec.exe_name,
        "packages": len(payload.get("packages") or []),
        "missing_license_files": [],
    }


def fake_macho64(cputype: int) -> bytes:
    return struct.pack("<IIIIIIII", MH_MAGIC_64, cputype, 0, 2, 0, 0, 0, 0)


def fake_pe(machine: int) -> bytes:
    pe_off = 64
    buf = bytearray(pe_off + 6)
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, pe_off)
    buf[pe_off : pe_off + 4] = b"PE\0\0"
    struct.pack_into("<H", buf, pe_off + 4, machine)
    return bytes(buf)


def fake_elf64(machine: int) -> bytes:
    hdr = bytearray(64)
    hdr[0:4] = b"\x7fELF"
    hdr[4] = 2
    hdr[5] = 1
    hdr[6] = 1
    struct.pack_into("<H", hdr, 18, machine)
    return bytes(hdr)


class PackageHelperTests(unittest.TestCase):
    def test_target_exe_names(self):
        self.assertEqual(resolve_target("aarch64-apple-darwin").exe_name, "mauri")
        self.assertEqual(resolve_target("x86_64-pc-windows-msvc").exe_name, "mauri.exe")
        self.assertEqual(archive_name_for("x86_64-unknown-linux-musl"), "mauri-x86_64-unknown-linux-musl.zip")
        with self.assertRaises(ValueError):
            resolve_target("wasm32-unknown-unknown")

    def test_magic_accepts_expected_images(self):
        cases = [
            ("aarch64-apple-darwin", fake_macho64(CPU_TYPE_ARM64)),
            ("x86_64-apple-darwin", fake_macho64(CPU_TYPE_X86_64)),
            ("x86_64-pc-windows-msvc", fake_pe(IMAGE_FILE_MACHINE_AMD64)),
            ("aarch64-pc-windows-msvc", fake_pe(IMAGE_FILE_MACHINE_ARM64)),
            ("x86_64-unknown-linux-gnu", fake_elf64(EM_X86_64)),
            ("x86_64-unknown-linux-musl", fake_elf64(EM_X86_64)),
            ("aarch64-unknown-linux-gnu", fake_elf64(EM_AARCH64)),
            ("aarch64-unknown-linux-musl", fake_elf64(EM_AARCH64)),
        ]
        for triple, data in cases:
            assert_binary_matches(data, resolve_target(triple))

    def test_magic_rejects_mismatched_images(self):
        with self.assertRaises(ValueError):
            assert_binary_matches(fake_macho64(CPU_TYPE_X86_64), resolve_target("aarch64-apple-darwin"))
        with self.assertRaises(ValueError):
            assert_binary_matches(fake_pe(IMAGE_FILE_MACHINE_ARM64), resolve_target("x86_64-pc-windows-msvc"))
        with self.assertRaises(ValueError):
            assert_binary_matches(fake_elf64(EM_AARCH64), resolve_target("x86_64-unknown-linux-musl"))
        with self.assertRaises(ValueError):
            assert_binary_matches(b"\xca\xfe\xba\xbe" + b"\0" * 12, resolve_target("aarch64-apple-darwin"))

    def test_readme_local_english(self):
        text = readme_text("aarch64-apple-darwin", "mauri")
        self.assertIn("Local packaging", text)
        self.assertIn("not a published release", text)
        self.assertIn("not signed", text)
        self.assertNotIn("http://", text.lower())
        self.assertNotIn("https://", text.lower())

    def test_require_complete_licenses(self):
        require_complete_licenses({"missing_license_files": []})
        with self.assertRaises(ValueError):
            require_complete_licenses({"missing_license_files": ["crate@1.0.0"]})

    def test_zip_normalized_and_verified(self):
        with tempfile.TemporaryDirectory(prefix="mauri-package-test-") as folder:
            root = Path(folder)
            out = root / "out"
            out.mkdir()
            foreign = out / "keep-me.txt"
            foreign.write_text("untouched\n", encoding="utf-8")
            spec = resolve_target("aarch64-apple-darwin")
            binary = fake_macho64(CPU_TYPE_ARM64)
            entries = build_entries(
                binary,
                spec,
                b"LICENSE TEXT\n",
                b"THIRD\n",
                b'{"packages":[],"missing_license_files":[]}\n',
            )
            archive_path = out / archive_name_for(spec.triple)
            checksum_path = out / checksum_name_for(spec.triple)
            assert_managed_output(archive_path, archive_path.name)
            assert_managed_output(checksum_path, checksum_path.name)
            checksum = write_zip(archive_path, entries)
            write_checksum(checksum_path, archive_path.name, checksum)
            verify_on_disk(archive_path, checksum_path, entries, archive_path.name, checksum)
            self.assertEqual(foreign.read_text(encoding="utf-8"), "untouched\n")
            # Managed overwrite of prior package outputs is allowed.
            checksum2 = write_zip(archive_path, entries)
            write_checksum(checksum_path, archive_path.name, checksum2)
            verify_on_disk(archive_path, checksum_path, entries, archive_path.name, checksum2)
            self.assertEqual(checksum, checksum2)

    def test_member_and_output_name_guards(self):
        with self.assertRaises(ValueError):
            assert_member_name("../mauri")
        with self.assertRaises(ValueError):
            assert_member_name("dir/mauri")
        with tempfile.TemporaryDirectory(prefix="mauri-package-test-") as folder:
            blocked = Path(folder) / "mauri-aarch64-apple-darwin.zip"
            blocked.mkdir()
            with self.assertRaises(ValueError):
                assert_managed_output(blocked, blocked.name)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path, help="prebuilt mauri binary path")
    parser.add_argument("rust_target", nargs="?", help="rustc target triple")
    parser.add_argument("output_dir", nargs="?", type=Path, help="directory for zip and .sha256")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run tempfile-backed unit tests and exit",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(PackageHelperTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if result.wasSuccessful() else 1
    if args.binary is None or args.rust_target is None or args.output_dir is None:
        parser.error("binary, rust_target, and output_dir are required unless --self-test is set")
    summary = package(args.binary, args.rust_target, args.output_dir)
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
