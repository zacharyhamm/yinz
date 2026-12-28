"""Check the published executable fixture without network access."""
import hashlib
from io import BytesIO
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
try:
    import previous
finally:
    sys.path.pop(0)


class PreviousReleaseTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.binary = Path(directory.name) / "yinz"
        self.archive = self.binary.with_name("archive.tar.gz")
        self.checksums = self.binary.with_name("SHA256SUMS")

    def bundle(self, *entries):
        with tarfile.open(self.archive, "w:gz") as archive:
            for name, kind in entries:
                entry = tarfile.TarInfo(name)
                entry.type = kind
                entry.size = 4 if entry.isfile() else 0
                archive.addfile(entry, BytesIO(b"test"))
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        return f"{digest}  ./{self.archive.name}\n"

    def test_linux_guest_uses_host_architecture(self):
        self.assertEqual(previous.target_for("Darwin", "arm64", True), "aarch64-unknown-linux-gnu")
        self.assertEqual(previous.target_for("Darwin", "arm64", False), "aarch64-apple-darwin")
        self.assertEqual(previous.target_for("Linux", "x86_64", False), "x86_64-unknown-linux-gnu")
        with self.assertRaises(ValueError):
            previous.target_for("Darwin", "x86_64", False)

    def test_extracts_only_the_verified_executable(self):
        line = self.bundle(("yinz", tarfile.REGTYPE), ("extra", tarfile.REGTYPE))
        self.checksums.write_text("ignored  ./another.tar.gz\n" + line)
        previous.verified_binary(self.archive, self.binary)
        self.assertEqual(self.binary.read_bytes(), b"test")
        self.assertEqual(self.binary.stat().st_mode & 0o777, 0o755)
        self.assertFalse(self.binary.with_name("extra").exists())
        with self.assertRaises(FileExistsError):
            previous.verified_binary(self.archive, self.binary)

    def test_bad_checksums_fail_before_extraction(self):
        line = self.bundle(("yinz", tarfile.REGTYPE))
        for text in ["", line + line, line.replace("./", "../"), "0" * 64 + line[64:]]:
            with self.subTest(text=text), self.assertRaisesRegex(ValueError, "checksum"):
                self.checksums.write_text(text)
                previous.verified_binary(self.archive, self.binary)
            self.assertFalse(self.binary.exists())

    def test_missing_duplicate_and_linked_executables_fail(self):
        regular = ("yinz", tarfile.REGTYPE)
        for entries in [[], [regular, regular], [("yinz", tarfile.SYMTYPE)], [("yinz", tarfile.LNKTYPE)]]:
            with self.subTest(entries=entries), self.assertRaisesRegex(ValueError, "executable"):
                self.checksums.write_text(self.bundle(*entries))
                previous.verified_binary(self.archive, self.binary)
            self.assertFalse(self.binary.exists())
