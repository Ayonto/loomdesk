"""Build the portable x64 Windows folder and ZIP using the local Gyan static FFmpeg build."""
import argparse
import json
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[2]
TEMPLATES = Path(__file__).resolve().parent
NAME = "LoomDesk-Windows-x64"


def cargo_output(*args):
    return subprocess.check_output(["cargo", *args], cwd=ROOT, encoding="utf-8")


def write_notices(metadata, destination):
    with destination.open("w", encoding="utf-8") as out:
        out.write("License files supplied with the Windows Cargo dependencies\n")
        for pkg in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
            if not pkg["source"]:
                continue
            base = Path(pkg["manifest_path"]).parent
            out.write(f"\n{pkg['name']} {pkg['version']}  {pkg['license'] or ''}\n")
            documents = {p for p in base.iterdir() if p.is_file()
                         and p.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"))}
            if pkg["license_file"]:
                documents.add(base / pkg["license_file"])
            if pkg["name"] == "opusic-sys":
                documents.add(base / "opus" / "COPYING")
            for doc in sorted(documents):
                out.write(f"\n{doc.name}\n{doc.read_text(encoding='utf-8', errors='replace')}\n")


def build_desktop(destination):
    framework = Path(os.environ["WINDIR"]) / "Microsoft.NET/Framework64/v4.0.30319"
    refs = [framework / name for name in ("System.dll", "System.Core.dll", "System.Xaml.dll",
            "System.Web.Extensions.dll", "System.Windows.Forms.dll")]
    refs.extend(framework / "WPF" / name for name in
                ("PresentationFramework.dll", "PresentationCore.dll", "WindowsBase.dll"))
    desktop = ROOT / "desktop"
    subprocess.run([framework / "csc.exe", "/nologo", "/target:winexe", "/platform:x64", "/optimize+",
                    "/utf8output", "/codepage:65001", f"/out:{destination}", f"/win32icon:{desktop / 'LoomDesk.ico'}",
                    f"/resource:{desktop / 'Shell.xaml'},Shell.xaml",
                    *(f"/reference:{r}" for r in refs), desktop / "Engine.cs", desktop / "Layout.cs"], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ffmpeg", default=shutil.which("ffmpeg.exe"),
                        help="path to ffmpeg.exe from the extracted Gyan static build")
    parser.add_argument("--output", type=Path, default=ROOT / "dist" / "direct")
    args = parser.parse_args()
    if not args.ffmpeg:
        parser.error("supply --ffmpeg or put the Gyan static ffmpeg.exe on PATH")
    ffmpeg = Path(args.ffmpeg).resolve(strict=True)
    ffmpeg_root = ffmpeg.parent.parent
    info = ffmpeg_root / "README.txt"
    if not info.is_file() or "64-bit static Windows build" not in info.read_text(encoding="utf-8"):
        parser.error("expected bin/ffmpeg.exe from the Gyan static distribution with its README.txt and LICENSE")

    host = next(line.split()[1] for line in subprocess.check_output(
        ["rustc", "-vV"], encoding="utf-8").splitlines() if line.startswith("host:"))
    if not host.startswith("x86_64-pc-windows-"):
        parser.error("run the packager with a Windows x64 Rust toolchain")
    metadata = json.loads(cargo_output("metadata", "--format-version", "1", "--locked", "--filter-platform", host))
    build = cargo_output("build", "--release", "--locked", "--bin", "loomdesk", "--message-format=json")
    loomdesk = next(Path(item["executable"]) for item in map(json.loads, build.splitlines())
                    if item.get("executable") and item["target"]["name"] == "loomdesk")
    # Check the PE machine field as Cargo can override the default build target.
    for binary in (loomdesk, ffmpeg):
        with binary.open("rb") as stream:
            stream.seek(0x3C)
            stream.seek(int.from_bytes(stream.read(4), "little"))
            if stream.read(6) != b"PE\0\0\x64\x86":
                parser.error(f"expected an x64 Windows binary at {binary}")

    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    folder = output / NAME
    folder.mkdir(exist_ok=True)
    desktop = Path(metadata["target_directory"]) / "release" / "LoomDesk Desktop.exe"
    build_desktop(desktop)
    sources = {
        "loomdesk.exe": loomdesk, "ffmpeg.exe": ffmpeg,
        "LoomDesk Desktop.exe": desktop,
        "START-HERE.txt": TEMPLATES / "START-HERE.txt",
        "Open LoomDesk.cmd": TEMPLATES / "Open LoomDesk.cmd",
        "README.md": ROOT / "README.md", "ROADMAP.md": ROOT / "ROADMAP.md",
        "LICENSE": ROOT / "LICENSE", "FFmpeg-LICENSE.txt": ffmpeg_root / "LICENSE",
        "FFmpeg-build.txt": info,
    }
    for name in ("IBMPlexMono-Regular.ttf", "IBMPlexMono-Bold.ttf", "OFL.txt"):
        sources[name] = ROOT / "crates/loomdesk/assets" / name
    for name in ("WINDOWS.md", "assets/icon.png", "assets/screenshots/loomdesk-dark.png",
                 "assets/screenshots/loomdesk-light.png", "assets/screenshots/loomdesk-settings.png"):
        sources[name] = ROOT / name
    notices = "Third-party-notices.txt"
    expected = set(sources) | {notices}
    if any(file.relative_to(folder).as_posix() not in expected for file in folder.rglob("*") if file.is_file()):
        parser.error("the output folder contains other files; choose a fresh --output to keep the bundle clean")
    for filename, source in sources.items():
        (folder / filename).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, folder / filename)
    write_notices(metadata, folder / notices)
    archive = output / f"{NAME}.zip"
    with tempfile.TemporaryDirectory(dir=output) as scratch:
        temp_zip = Path(scratch) / archive.name
        with zipfile.ZipFile(temp_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=5) as z:
            for filename in sorted(expected):
                z.write(folder / filename, filename)
        os.replace(temp_zip, archive)
    print(folder)
    print(archive)


if __name__ == "__main__":
    main()
