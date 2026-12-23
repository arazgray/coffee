"""Stage the UCRT64 runtime in a private directory next to Coffee.exe.

Run within the MSYS2 UCRT64 build environment, not on an end user's machine.
"""

from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
import os
import re
from shutil import copy2, copyfileobj
import subprocess
import sys
import tempfile
from urllib.request import urlopen
from zipfile import ZipFile, ZIP_STORED


prefix, stage, sources_zip = map(Path, sys.argv[1:])
windows = Path(subprocess.check_output(
    ["cygpath", "-u", os.environ.get("SYSTEMROOT") or os.environ.get("SystemRoot", r"C:\Windows")],
    text=True).strip())
system = windows / "System32"
binary = prefix / "bin"
providers = {file.name.casefold(): file for file in binary.glob("*.dll")}


def imports(path):
    details = subprocess.check_output(["/usr/bin/objdump", "-p", path], text=True)
    return re.findall(r"DLL Name:\s*(\S+)", details, re.IGNORECASE)


raw = list(binary.glob("libraw_r-*.dll"))
if len(raw) != 1:
    raise ValueError(f"Expected one UCRT64 LibRaw runtime, found {raw}")
pending = [stage / "Coffee.exe", *raw, *(binary / name for name in
           ("libmpv-2.dll", "libheif.dll", "ffmpeg.exe", "ffprobe.exe"))]
seen, packages = set(), set()
while pending:
    path = pending.pop()
    if path.name.casefold() in seen:
        continue
    seen.add(path.name.casefold())
    for name in imports(path):
        provider = providers.get(name.casefold())
        if provider:
            pending.append(provider)
        elif not (system / name).is_file() and not name.lower().startswith(("api-ms-", "ext-ms-")):
            raise ValueError(f"{path.name} imports {name}, which was not found in UCRT64 or System32")
    if path.parent == binary:
        copy2(path, stage / path.name)
        packages.add(subprocess.check_output(
            ["pacman", "-Qoq", str(path)], text=True).strip())

licenses = stage / "licenses"
licenses.mkdir(exist_ok=True)
copy2("packaging/GPL-3.txt", licenses / "GPL-3.txt")
copy2("packaging/WINDOWS-RUNTIME.txt", stage / "WINDOWS-RUNTIME.txt")
for package in sorted(packages):
    files = subprocess.check_output(["pacman", "-Qlq", package], text=True).splitlines()
    for filename in files:
        path = Path(filename)
        if "licenses" in path.parts and path.is_file():
            target = licenses / package / path.parent.name / path.name
            target.parent.mkdir(parents=True, exist_ok=True)
            copy2(path, target)
def source_archive(package):
    _, version = subprocess.check_output(["pacman", "-Q", package], text=True).strip().split()
    version_no_epoch = version.split(":")[-1]
    for entry in dict.fromkeys([f"{package}-{version}", f"{package}-{version_no_epoch}"]):
        record = subprocess.run(["/usr/bin/bsdtar", "-xOf", "/var/lib/pacman/sync/ucrt64.db",
                                 f"{entry}/desc"], text=True, capture_output=True)
        if record.returncode == 0:
            break
    else:
        raise RuntimeError(f"Cannot find exact source metadata for {package} {version}")
    base = re.search(r"^%BASE%\n([^\n]+)$", record.stdout, re.M)[1]
    recorded_version = re.search(r"^%VERSION%\n([^\n]+)$", record.stdout, re.M)[1]
    if recorded_version != version:
        raise RuntimeError(f"Runtime version changed: {package} {version} != {recorded_version}")
    source = f"{base}-{version_no_epoch}.src.tar.zst"
    return version, source, f"https://mirror.msys2.org/mingw/sources/{source}"


sources = {}
manifest_path = licenses / "MSYS2-packages.txt"
with manifest_path.open("w", encoding="utf-8") as manifest:
    manifest.write("Runtime binaries from MSYS2 UCRT64. The matching source archives are in the release.\n")
    for package in sorted(packages):
        version, archive, url = source_archive(package)
        manifest.write(f"{package} {version}\n  https://packages.msys2.org/packages/{package}\n  {url}\n")
        sources[archive] = url


def fetch_source(root, item):
    name, url = item
    path = root / name
    for host_url in (url, url.replace("mirror.msys2.org", "repo.msys2.org"), url):
        try:
            with urlopen(host_url, timeout=100) as upstream, path.open("wb") as out:
                copyfileobj(upstream, out)
            members = subprocess.check_output(["/usr/bin/bsdtar", "-tf", str(path)], text=True)
            if not any(member.endswith("/PKGBUILD") for member in members.splitlines()):
                raise ValueError("Archive does not contain a package recipe")
            return path
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            print(f"{host_url}: {error}", file=sys.stderr)
    raise RuntimeError(f"Could not verify corresponding source for {name}")


with tempfile.TemporaryDirectory(prefix="coffee-runtime-sources-") as temp:
    root = Path(temp)
    with ThreadPoolExecutor(max_workers=8) as pool:
        files = list(pool.map(lambda item: fetch_source(root, item), sorted(sources.items())))
    with ZipFile(sources_zip, "w", compression=ZIP_STORED) as output:
        output.write(manifest_path, manifest_path.name)
        output.write("packaging/WINDOWS-RUNTIME.txt", "WINDOWS-RUNTIME.txt")
        for path in files:
            output.write(path, path.name)
if sources_zip.stat().st_size >= 2_000_000_000:
    raise ValueError("Runtime sources exceed the release asset size limit")
