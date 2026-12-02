"""Build a platform package, then unpack it for executable smoke tests."""

from argparse import ArgumentParser
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile
import hashlib
import plistlib
import re
import shutil
import subprocess
import tarfile
import tomllib
from dependency_notices import write_notices


def checked_run(*command):
    subprocess.run(command, check=True)


def mac_bundle(package, executable, version):
    bundle = package / "Beforeline.app"
    contents = bundle / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    shutil.copy2(executable, contents / "MacOS/beforeline")
    metadata = {
        "CFBundleExecutable": "beforeline",
        "CFBundleIdentifier": "io.github.finalpantasy.beforeline",
        "CFBundleName": "Beforeline",
        "CFBundlePackageType": "APPL",
        "CFBundleIconFile": "Beforeline.icns",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "LSMinimumSystemVersion": "13.0",
        "LSApplicationCategoryType": "public.app-category.utilities",
        "NSHighResolutionCapable": True,
    }
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump(metadata, stream)
    build_mac_icon(package / "docs/app-icon.png", contents / "Resources/Beforeline.icns")
    checked_run("codesign", "--force", "--sign", "-", bundle)


def build_mac_icon(source, destination):
    with TemporaryDirectory() as scratch:
        iconset = Path(scratch) / "Beforeline.iconset"
        iconset.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                suffix = "@2x" if scale == 2 else ""
                output = iconset / f"icon_{size}x{size}{suffix}.png"
                pixels = str(size * scale)
                checked_run("sips", "--resampleHeightWidth", pixels, pixels, source, "--out", output)
        checked_run("iconutil", "--convert", "icns", iconset, "--output", destination)


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--platform", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--extract", type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if not re.fullmatch(r"(?:macOS|Linux|Windows)-(?:arm64|x86_64)", args.platform):
        parser.error("Unsupported platform label")
    platform = args.platform.split("-", 1)[0]
    extension = ".tar.gz" if platform == "Linux" else ".zip"
    archive = args.output.resolve() / f"Beforeline-{version}-{args.platform}{extension}"
    archive.parent.mkdir(parents=True, exist_ok=True)
    args.extract.mkdir(parents=True, exist_ok=True)
    if archive.exists() or (args.extract / "Beforeline").exists():
        parser.error("Package and extraction destinations must be new")

    with TemporaryDirectory() as scratch:
        package = Path(scratch) / "Beforeline"
        package.mkdir()
        for document in ("README.md", "LICENSE", "docs/beforeline.png", "docs/history-search.png", "assets/SpaceGrotesk-OFL.txt"):
            destination = package / document
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(root / document, destination)
        shutil.copy2(root / "assets/beforeline-icon.png", package / "docs/app-icon.png")
        write_notices(root, package / "THIRD-PARTY-NOTICES.txt")
        if platform == "macOS":
            mac_bundle(package, args.exe, version)
            checked_run("ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", package, archive)
            checked_run("ditto", "-x", "-k", archive, args.extract)
        elif platform == "Linux":
            shutil.copy2(args.exe, package / "beforeline")
            with tarfile.open(archive, "x:gz") as bundle:
                bundle.add(package, arcname="Beforeline")
            with tarfile.open(archive) as bundle:
                bundle.extractall(args.extract, filter="data")
        else:
            shutil.copy2(args.exe, package / "beforeline.exe")
            with ZipFile(archive, "x", compression=ZIP_DEFLATED) as bundle:
                for path in sorted(package.rglob("*")):
                    if path.is_file():
                        bundle.write(path, path.relative_to(package.parent).as_posix())
            with ZipFile(archive) as bundle:
                if bundle.testzip() is not None:
                    raise RuntimeError("Archive CRC check failed")
                bundle.extractall(args.extract)

    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    archive.with_name(archive.name + ".sha256").write_text(f"{digest}  {archive.name}\n", encoding="ascii")
    print(archive.name)


if __name__ == "__main__":
    main()
