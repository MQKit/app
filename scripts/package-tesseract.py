"""Builds the Tesseract engine the app downloads (engines.toml [tesseract]), the same bytes
every time, and the archive of sources that goes with it:

  python scripts/package-tesseract.py [out folder]     (default dist/engines)

Tesseract has no official Windows archive, only an installer: the Windows build that the
Tesseract documentation points to (Universität Mannheim), unpacked with 7-Zip (nothing is
installed), keeping tesseract.exe and the libraries it loads. Text models: tessdata_fast,
one per language of the app's interface. Both archives go to github.com/MQKit/engines,
which is where the app downloads the engine from:

  gh release create tesseract-<version> -R MQKit/engines <engine zip> <sources zip>

Two of the libraries are copyleft (JBIG-KIT: GPL-2.0-or-later, GNU libiconv:
LGPL-2.1-or-later): their source code, and the MSYS2 recipes they were built with, are
in the sources archive, published next to the engine."""
import hashlib, io, json, os, shutil, subprocess, sys, tempfile, urllib.request, zipfile

VERSION = "5.4.0.20240606-fast"
INSTALLER = ("https://github.com/UB-Mannheim/tesseract/releases/download/v5.4.0.20240606/tesseract-ocr-w64-setup-5.4.0.20240606.exe",
             50175248, "c885fff6998e0608ba4bb8ab51436e1c6775c2bafc2559a19b423e18678b60c9")
SEVEN_ZIP = r"C:\Program Files\7-Zip\7z.exe"

# The files tesseract.exe needs (its imports, followed through the libraries).
PROGRAM = ["tesseract.exe", "libtesseract-5.dll", "libleptonica-6.dll", "libarchive-13.dll", "libb2-1.dll", "libbz2-1.dll",
           "libcrypto-3-x64.dll", "libdeflate.dll", "libexpat-1.dll", "libgcc_s_seh-1.dll", "libgif-7.dll", "libiconv-2.dll",
           "libjbig-0.dll", "libjpeg-8.dll", "libLerc.dll", "liblz4.dll", "liblzma-5.dll", "libopenjp2-7.dll", "libpng16-16.dll",
           "libsharpyuv-0.dll", "libstdc++-6.dll", "libtiff-6.dll", "libwebp-7.dll", "libwebpmux-3.dll", "libwinpthread-1.dll",
           "libzstd.dll", "zlib1.dll"]

MODELS_COMMIT = "87416418657359cb625c412a48b6e1d6d41c29bd"
MODELS = {
    "eng": "7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2",
    "ron": "9adfde6b51ba4b97efd10ea37c3070fd3fc2bad7815e81f5c3c198cd96216cc9",
    "deu": "19d219bbb6672c869d20a9636c6816a81eb9a71796cb93ebe0cb1530e2cdb22d",
    "fra": "ced037562e8c80c13122dece28dd477d399af80911a28791a66a63ac1e3445ca",
    "spa": "6f2e04d02774a18f01bed44b1111f2cd7f3ba7ac9dc4373cd3f898a40ea6b464",
    "ita": "b8f89e1e785118dac4d51ae042c029a64edb5c3ee42ef73027a6d412748d8827",
    "por": "c4932b937207a9514b7514d518b931a99938c02a28a5a5a553f8599ed58b7deb",
    "pol": "c4476cdbc0e33d898d32345122b7be1cbf85ace15f920f06c7714756e1ef79b2",
    "tur": "7393381111e1152420fc4092cb44eef4237580d21b92bf30d7d221aad192c6b7",
    "rus": "e16e5e036cce1d9ec2b00063cf8b54472625b9e14d893a169e2b0dedeb4df225",
    "chi_sim": "a5fcb6f0db1e1d6d8522f39db4e848f05984669172e584e8d76b6b3141e1f730",
    "jpn": "1f5de9236d2e85f5fdf4b3c500f2d4926f8d9449f28f5394472d9e8d83b91b4d",
}

# Sources for the copyleft libraries: upstream archives and MSYS2's build recipes.
SOURCES = [
    ("jbigkit-2.1.tar.gz", "https://www.cl.cam.ac.uk/~mgk25/jbigkit/download/jbigkit-2.1.tar.gz"),
    ("libiconv-1.17.tar.gz", "https://ftp.gnu.org/pub/gnu/libiconv/libiconv-1.17.tar.gz"),
]
RECIPES = [("mingw-w64-jbigkit", "828182ad91f260eba55f388ef5f9d310e888711c"),
           ("mingw-w64-libiconv", "093ab192533820af5b5d8a333db35e550ec89829")]

NOTICE = """MQKit's Tesseract engine
========================

Tesseract OCR {tver} (Apache-2.0), https://github.com/tesseract-ocr/tesseract
Windows build: Universität Mannheim, https://github.com/UB-Mannheim/tesseract
  ({installer}), unpacked, unchanged; only the program and the libraries it loads kept.
Text models: tessdata_fast (Apache-2.0), https://github.com/tesseract-ocr/tessdata_fast
  commit {commit}: {models}

Libraries, their licences and sources:
  libtesseract-5.dll       Tesseract OCR            Apache-2.0                 https://github.com/tesseract-ocr/tesseract
  libleptonica-6.dll       Leptonica                BSD-2-Clause               http://www.leptonica.org
  libarchive-13.dll        libarchive               BSD-2-Clause               https://www.libarchive.org
  libb2-1.dll              BLAKE2 (libb2)           CC0-1.0                    https://github.com/BLAKE2/libb2
  libbz2-1.dll             bzip2                    bzip2-1.0.6                https://sourceware.org/bzip2
  libcrypto-3-x64.dll      OpenSSL 3                Apache-2.0                 https://www.openssl.org
  libdeflate.dll           libdeflate               MIT                        https://github.com/ebiggers/libdeflate
  libexpat-1.dll           Expat                    MIT                        https://libexpat.github.io
  libgcc_s_seh-1.dll       GCC runtime              GPL-3.0 with the GCC Runtime Library Exception  https://gcc.gnu.org
  libgif-7.dll             GIFLIB                   MIT                        https://giflib.sourceforge.net
  libiconv-2.dll           GNU libiconv 1.17        LGPL-2.1-or-later          https://www.gnu.org/software/libiconv  (source: see below)
  libjbig-0.dll            JBIG-KIT 2.1             GPL-2.0-or-later           https://www.cl.cam.ac.uk/~mgk25/jbigkit  (source: see below)
  libjpeg-8.dll            libjpeg-turbo            IJG, BSD-3-Clause, Zlib    https://libjpeg-turbo.org
  libLerc.dll              LERC                     Apache-2.0                 https://github.com/Esri/lerc
  liblz4.dll               LZ4                      BSD-2-Clause               https://github.com/lz4/lz4
  liblzma-5.dll            XZ Utils                 0BSD                       https://tukaani.org/xz
  libopenjp2-7.dll         OpenJPEG                 BSD-2-Clause               https://www.openjpeg.org
  libpng16-16.dll          libpng                   libpng-2.0                 http://www.libpng.org
  libsharpyuv-0.dll, libwebp-7.dll, libwebpmux-3.dll
                           libwebp                  BSD-3-Clause               https://chromium.googlesource.com/webm/libwebp
  libstdc++-6.dll          GCC libstdc++            GPL-3.0 with the GCC Runtime Library Exception  https://gcc.gnu.org
  libtiff-6.dll            LibTIFF                  libtiff                    https://libtiff.gitlab.io/libtiff
  libwinpthread-1.dll      mingw-w64 winpthreads    MIT, ZPL-2.1               https://www.mingw-w64.org
  libzstd.dll              Zstandard                BSD-3-Clause               https://github.com/facebook/zstd
  zlib1.dll                zlib                     Zlib                       https://zlib.net

The source code of JBIG-KIT 2.1 and GNU libiconv 1.17, with the MSYS2 recipes they were
built with, is in tesseract-{version}-sources.zip, published with this archive at
https://github.com/MQKit/engines/releases/tag/tesseract-{version}
"""


def fetch(url):
    req = urllib.request.Request(url, headers={"User-Agent": "MQKit-package-tesseract"})
    with urllib.request.urlopen(req) as r:
        return r.read()


def checked(data, size, sha, what):
    got = hashlib.sha256(data).hexdigest()
    if (size and len(data) != size) or got != sha:
        sys.exit(f"{what}: unexpected file (size {len(data)}, sha256 {got})")
    return data


def deterministic_zip(path, entries):
    """Entries (name, bytes) in name order, one fixed date: the same archive every time."""
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name, data in sorted(entries):
            info = zipfile.ZipInfo(name, date_time=(2024, 6, 6, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            z.writestr(info, data)


def main():
    out = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "dist", "engines"))
    os.makedirs(out, exist_ok=True)
    work = tempfile.mkdtemp(prefix="mqkit-tesseract-")
    try:
        url, size, sha = INSTALLER
        setup = os.path.join(work, "setup.exe")
        open(setup, "wb").write(checked(fetch(url), size, sha, "installer"))
        unpacked = os.path.join(work, "unpacked")
        subprocess.run([SEVEN_ZIP, "x", "-y", f"-o{unpacked}", setup], check=True, stdout=subprocess.DEVNULL)
        entries = [(name, open(os.path.join(unpacked, name), "rb").read()) for name in PROGRAM]
        entries.append(("LICENSE", open(os.path.join(unpacked, "doc", "LICENSE"), "rb").read()))
        for lang, msha in MODELS.items():
            data = fetch(f"https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/{MODELS_COMMIT}/{lang}.traineddata")
            entries.append((f"tessdata/{lang}.traineddata", checked(data, 0, msha, lang)))
        notice = NOTICE.format(tver=VERSION.split(".2024")[0], installer=os.path.basename(url), commit=MODELS_COMMIT,
                               models=", ".join(MODELS), version=VERSION)
        entries.append(("THIRD-PARTY.txt", notice.encode("utf-8")))
        engine_zip = os.path.join(out, f"tesseract-{VERSION}-win64.zip")
        deterministic_zip(engine_zip, entries)

        src = [(name, fetch(u)) for name, u in SOURCES]
        for folder, commit in RECIPES:
            listing = json.loads(fetch(f"https://api.github.com/repos/msys2/MINGW-packages/contents/{folder}?ref={commit}"))
            for f in listing:
                if f["type"] == "file":
                    src.append((f"msys2/{folder}/{f['name']}", fetch(f["download_url"])))
        src.append(("README.txt", (f"Sources for the copyleft libraries in tesseract-{VERSION}-win64.zip:\n"
                                   "  JBIG-KIT 2.1 (GPL-2.0-or-later): jbigkit-2.1.tar.gz\n"
                                   "  GNU libiconv 1.17 (LGPL-2.1-or-later): libiconv-1.17.tar.gz\n"
                                   "Built by MSYS2 with the recipes in msys2/ (PKGBUILD and patches), from\n"
                                   "https://github.com/msys2/MINGW-packages: "
                                   + ", ".join(f"{f} at {c}" for f, c in RECIPES) + "\n").encode()))
        sources_zip = os.path.join(out, f"tesseract-{VERSION}-sources.zip")
        deterministic_zip(sources_zip, src)
        for p in (engine_zip, sources_zip):
            data = open(p, "rb").read()
            print(f"{os.path.basename(p)}  size = {len(data)}  sha256 = {hashlib.sha256(data).hexdigest()}")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
