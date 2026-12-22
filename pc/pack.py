"""Builds the Windows app: python pc/pack.py -> dist/Sonus and, with Inno Setup, installer/Sonus_Setup_v<version>.exe

Needs Rust and the Visual C++ build tools. Everything downloaded is checked against the digests written here.
"""
import hashlib, os, re, shutil, subprocess, sys, tempfile, urllib.request, zipfile
from pathlib import Path

PC = Path(__file__).resolve().parent
ROOT = PC.parent
CACHE = ROOT / "build_bin"
OUT = ROOT / "dist" / "Sonus"
VERSION = re.search(r'^version = "([^"]+)"', (PC / "Cargo.toml").read_text(encoding="utf-8"), re.M).group(1)
# name: (address, file in the zip, digest of that file)
TOOLS = {
    "ffmpeg.exe": ("https://github.com/GyanD/codexffmpeg/releases/download/9.0.2/ffmpeg-9.0.2-essentials_build.zip", "ffmpeg.exe", "3256173f3f8bffd7df12227c68adf68025edb1832273a9530688a7bb1ed8edec"),
    "deno.exe": ("https://github.com/denoland/deno/releases/download/v2.9.8/deno-x86_64-pc-windows-msvc.zip", "deno.exe", "924397800533d3eb0ed0c889b20ad70e18b970d93acd8135bc043f425e528266"),
}
PYTHON = ("https://www.python.org/ftp/python/3.13.9/python-3.13.9-embed-amd64.zip", "91d828c2da3a029b41699e918674a0cb379c02cf20dab9c501306885f837402a")


def digest(path):
    with open(path, "rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def download(url, target):
    print("Scarico", url, flush=True)
    with urllib.request.urlopen(url, timeout=60) as answer, open(target, "wb") as handle:
        shutil.copyfileobj(answer, handle)


def tool(name):
    url, inside, wanted = TOOLS[name]
    target = CACHE / name
    if not target.is_file() or digest(target) != wanted:
        with tempfile.TemporaryDirectory() as folder:
            package = Path(folder) / "package.zip"
            download(url, package)
            with zipfile.ZipFile(package) as archive:
                entry = next(entry for entry in archive.namelist() if entry.rsplit("/", 1)[-1] == inside)
                with archive.open(entry) as source, open(target, "wb") as handle:
                    shutil.copyfileobj(source, handle)
        if digest(target) != wanted:
            target.unlink()
            sys.exit(f"{name}: il file scaricato non è quello atteso")
    return target


def runtime(folder):
    """What the app starts beside itself: ffmpeg, the YouTube engine and the small Python that runs it."""
    folder.mkdir(parents=True)
    for name in TOOLS:
        shutil.copy2(tool(name), folder / name)
    package = CACHE / "python.zip"
    if not package.is_file() or digest(package) != PYTHON[1]:
        download(PYTHON[0], package)
        if digest(package) != PYTHON[1]:
            sys.exit("Python: il file scaricato non è quello atteso")
    with zipfile.ZipFile(package) as archive:
        archive.extractall(folder / "python")
    subprocess.run([sys.executable, "-m", "pip", "download", "--disable-pip-version-check", "-q", "--no-deps", "--require-hashes", "--only-binary", ":all:",
                    "--python-version", "3.13", "--platform", "win_amd64", "--platform", "any", "-r", str(PC / "helper" / "engine.txt"), "-d", str(folder / "engine")], check=True)
    shutil.copy2(PC / "helper" / "sonus_youtube.py", folder)


def innoSetup():
    places = [os.environ.get("ProgramFiles(x86)", ""), os.environ.get("ProgramFiles", ""), os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs")]
    return next((path for path in (os.path.join(place, "Inno Setup 6", "ISCC.exe") for place in places) if os.path.isfile(path)), None)


def main():
    CACHE.mkdir(exist_ok=True)
    print(f"Creo Sonus {VERSION}...", flush=True)
    # The C++ runtime goes inside the program, so nothing else has to be installed
    environment = dict(os.environ, RUSTFLAGS="-C target-feature=+crt-static")
    subprocess.run(["cmd", "/c", str(PC / "dev.cmd"), "build", "--release", "--bin", "sonus", "--locked"], check=True, env=environment)
    if OUT.exists():
        shutil.rmtree(OUT)
    runtime(OUT / "runtime")
    shutil.copy2(PC / "target" / "release" / "sonus.exe", OUT / "Sonus.exe")
    iscc = innoSetup()
    if not iscc:
        sys.exit("Inno Setup 6 non trovato (https://jrsoftware.org/isdl.php): la cartella dist\\Sonus è comunque pronta")
    subprocess.run([iscc, "/Q", "installer.iss"], check=True, cwd=ROOT, env=dict(os.environ, KM_VERSION=VERSION))
    print("Installer pronto:", ROOT / "installer" / f"Sonus_Setup_v{VERSION}.exe")


if __name__ == "__main__":
    main()
