"""Build a Jellyfin catalog from the same binaries as the standalone releases."""
import hashlib
import json
import sys
import tarfile
import xml.etree.ElementTree as ET
import zipfile
from datetime import datetime, timezone
from pathlib import Path


def package(folder, repository, version):
    project = ET.parse("plugin/Jellyfin.Plugin.RemoteTranscode.csproj")
    controller = project.find(".//PackageReference[@Include='Jellyfin.Controller']")
    build = version.split(".")[3]
    dll = "Jellyfin.Plugin.RemoteTranscode.dll"
    archive = folder / "RemoteTranscode-Jellyfin.zip"
    image = folder / "RemoteTranscode.png"
    release = f"https://github.com/{repository}/releases/download/build-{build}"
    with tarfile.open(folder / "RemoteTranscode-Linux-arm64.tar.gz") as pi, \
            zipfile.ZipFile(folder / "RemoteTranscode-macOS-arm64.zip") as mac, \
            zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as plugin:
        files = {
            dll: pi.extractfile(f"RemoteTranscode/{dll}").read(),
            image.name: image.read_bytes(),
            "jrt-linux-arm64": pi.extractfile("RemoteTranscode/jrt").read(),
            "jrt-linux-x64": (folder / "jrt-linux-x64").read_bytes(),
            "jrt-osx-arm64": mac.read("Remote Transcode.app/Contents/MacOS/jrt"),
        }
        for name, binary in files.items():
            if not binary:
                raise ValueError(f"Empty package file: {name}")
            # Actions artifacts lose Unix modes. Jellyfin restores them from the ZIP.
            entry = zipfile.ZipInfo(name)
            entry.external_attr = (0o100755 if name.startswith("jrt-") else 0o100644) << 16
            plugin.writestr(entry, binary, zipfile.ZIP_DEFLATED)

    manifest = [{
        "guid": "ce6c4aeb-57d3-4b58-84c7-3bef893a96bd",
        "name": "Remote Transcode",
        "owner": repository.split("/")[0],
        "category": "General",
        "imageUrl": f"{release}/{image.name}",
        "overview": "Send local-file HLS jobs to a remote FFmpeg worker.",
        "description": "For Linux ARM64, Linux x64 and Apple silicon servers. "
                       "Enter the worker address and shared JRT key in the plugin settings before enabling.",
        "versions": [{
            "version": version,
            "targetAbi": controller.attrib["Version"] + ".0",
            "sourceUrl": f"{release}/{archive.name}",
            "checksum": hashlib.md5(archive.read_bytes(), usedforsecurity=False).hexdigest(),
            "timestamp": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "changelog": f"https://github.com/{repository}/releases/tag/build-{build}",
        }],
    }]
    (folder / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    package(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
