#!/usr/bin/env python3
"""Package a release and verify installation by default. Run from the repository root."""
import argparse
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tempfile

TARGETS = {
    "x86_64-unknown-linux-gnu": ("Linux", "x86_64"),
    "aarch64-unknown-linux-gnu": ("Linux", "aarch64"),
    "aarch64-apple-darwin": ("Darwin", "arm64"),
}


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def package(target, cross=False, *, verify=True):
    if cross and target not in ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"):
        raise RuntimeError("Cross packaging supports only Linux x86_64 and aarch64")
    if verify and not cross and (platform.system(), platform.machine()) != TARGETS[target]:
        raise RuntimeError("Release target does not match native runner")
    binary = (Path("target") / target / "release/yinz" if cross else Path("target/release/yinz")).resolve()
    if verify:
        binary_type = run("file", str(binary))
        expected_arch = {"x86_64": "x86-64", "aarch64": "ARM aarch64", "arm64": "arm64"}[TARGETS[target][1]]
        expected_format = "ELF 64-bit" if TARGETS[target][0] == "Linux" else "Mach-O"
        if expected_arch not in binary_type or expected_format not in binary_type:
            raise RuntimeError(f"Incorrect executable architecture: {binary_type}")
        print(binary_type)
    if cross:
        dependencies = run("readelf", "-d", str(binary))
    elif platform.system() == "Darwin":
        dependencies = run("otool", "-L", str(binary))
        if verify:
            for line in dependencies.splitlines()[1:]:
                dependency = line.strip().split(" (", 1)[0]
                if not dependency.startswith(("/usr/lib/", "/System/Library/")):
                    raise RuntimeError(f"Non-system macOS dependency: {dependency}")
    else:
        dependencies = run("ldd", str(binary))
        if verify and "not found" in dependencies:
            raise RuntimeError(dependencies)
    print(dependencies)
    output = Path("dist")
    output.mkdir(exist_ok=True)
    archive = output / f"yinz-{target}.tar.gz"
    # Keep the previous artifact intact until all validation succeeds. The
    # temporary archive shares its filesystem, so publication is one rename.
    with tempfile.TemporaryDirectory(dir=output, prefix=".package-") as temp:
        root = Path(temp)
        staged_archive = root / archive.name
        stage = root / "stage"
        stage.mkdir()
        shutil.copy2(binary, stage / "yinz")
        shutil.copytree("yinz-builtins/assets/plugins/web/static", stage / "plugins/builtins/web/static")
        shutil.copy2("scripts/release/install.sh", stage / "install.sh")
        shutil.copy2("LICENSE", stage / "LICENSE")
        # The archive omits docs/. Keep links pinned to the published release.
        tag = os.environ.get("RELEASE_TAG", "")
        docs = f"https://github.com/zacharyhamm/yinz/blob/{tag or 'main'}/docs/"
        readme = Path("README.md").read_text(encoding="utf-8")
        (stage / "README.md").write_text(readme.replace("](docs/", f"]({docs}"), encoding="utf-8")
        (stage / "DEPENDENCIES.txt").write_text(dependencies + "\n")
        with tarfile.open(staged_archive, "w:gz") as bundle:
            for path in sorted(stage.iterdir()):
                bundle.add(path, arcname=path.name)
        if verify:
            verify_installation(staged_archive, root, stage, tag, cross)
        os.replace(staged_archive, archive)
    print(archive)


def verify_installation(staged_archive, root, stage, tag, cross):
    extracted = root / "extracted"
    with tarfile.open(staged_archive) as bundle:
        bundle.extractall(extracted, filter="data")
    destination = root / "installed with spaces"
    subprocess.run([str(extracted / "install.sh"), "--bin-dir", str(destination / "bin"),
                    "--data-dir", str(destination / "data")], check=True)
    for source in (stage / "plugins/builtins").rglob("*"):
        if source.is_file():
            installed = destination / "data/plugins/builtins" / source.relative_to(stage / "plugins/builtins")
            if installed.read_bytes() != source.read_bytes():
                raise RuntimeError(f"Incorrect installed plugin: {installed}")
    if not cross:
        version = run(str(destination / "bin/yinz"), "--version")
        expected = tag.removeprefix("v")
        if expected and version != f"yinz {expected}":
            raise RuntimeError(f"Unexpected version: {version}")
        print(version)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--cross", action="store_true", help="Package a target-specific binary without executing it")
    parser.add_argument("--archive-only", action="store_true", help="Skip binary checks and installation tests")
    args = parser.parse_args()
    package(args.target, cross=args.cross, verify=not args.archive_only)
