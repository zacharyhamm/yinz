"""Fetch the previous executable for cargo x ci previous-release."""
import argparse
import hashlib
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tempfile

from package import TARGETS


def target_for(system, machine, remote):
    if remote:
        # The SSH guest runs Debian even on macOS.
        system = "Linux"
        if machine == "arm64":
            machine = "aarch64"
    for target, host in TARGETS.items():
        if host == (system, machine):
            return target
    raise ValueError(f"No published binary for {system} {machine}")


def verified_binary(archive, destination):
    hashes = []
    for line in archive.with_name("SHA256SUMS").read_text().splitlines():
        digest, filename = line.split(maxsplit=1)
        if filename in (archive.name, f"./{archive.name}"):
            hashes.append(digest)
    with archive.open("rb") as file:
        checksum = hashlib.sha256()
        for block in iter(lambda: file.read(1024 * 1024), b""):
            checksum.update(block)
        if hashes != [checksum.hexdigest()]:
            raise ValueError(f"Missing, duplicate or wrong checksum for {archive.name}")
        file.seek(0)
        with tarfile.open(fileobj=file, mode="r:gz") as bundle:
            binaries = [entry for entry in bundle if entry.name in ("yinz", "./yinz")]
            if len(binaries) != 1 or not binaries[0].isfile():
                raise ValueError("Expected a single regular yinz executable")
            # Never unpack paths, permissions or links supplied by the archive.
            with bundle.extractfile(binaries[0]) as source, destination.open("xb") as out:
                shutil.copyfileobj(source, out)
    destination.chmod(0o755)


def download(destination, remote):
    target = target_for(platform.system(), platform.machine(), remote)
    with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
        archive = Path(directory) / f"yinz-{target}.tar.gz"
        # Omitting the tag selects the latest published, non-prerelease version.
        subprocess.run(
            ["gh", "release", "download", "--repo", "zacharyhamm/yinz",
             "--pattern", archive.name, "--pattern", "SHA256SUMS", "--dir", directory],
            check=True,
        )
        verified_binary(archive, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--remote", action="store_true")
    args = parser.parse_args()
    download(args.destination, args.remote)
