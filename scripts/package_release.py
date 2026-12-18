"""Stage two local release candidates, verify APK identity and audit both payloads."""
import argparse
import base64
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

from release import plan, release_repo, versions
from privacy_check import ROOT, check, git, package, source


def signer_pin(name):
    pin = os.environ[name].replace(":", "").lower()
    if not re.fullmatch("[0-9a-f]{64}", pin):
        raise ValueError("invalid signing certificate pin")
    return pin


def verify_android_signer(output):
    digests = re.findall(rb"Signer #\d+ certificate SHA-256 digest: ([0-9a-fA-F]{64})", output)
    names = re.findall(rb"(?m)^Signer #\d+ certificate DN: ([^\r\n]+)", output)
    if [v.decode().lower() for v in digests] != [signer_pin("PURECLOUD_SIGNER_SHA256")]:
        raise ValueError("Android certificate mismatch")
    if names not in ([b"CN=PureCloud"], [b"CN=PureCloud Release"]):
        raise ValueError("unexpected Android certificate subject")


def verify_windows_signer(path, private, allow_unsigned=False):
    # Only inspect the extracted candidate. Never run the executable or log certificate fields.
    command = """
$ErrorActionPreference = 'Stop'
$s = Get-AuthenticodeSignature -LiteralPath $env:PURECLOUD_VERIFY_EXE
if ($s.Status -eq 'NotSigned') { exit 3 }
if ($s.Status -ne 'Valid' -or $s.SignatureType -ne 'Authenticode') { exit 2 }
[Console]::Out.Write([Convert]::ToBase64String($s.SignerCertificate.RawData))
"""
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    result = subprocess.run([str(powershell), "-NoProfile", "-NonInteractive", "-Command", command],
                            capture_output=True, env={**os.environ, "PURECLOUD_VERIFY_EXE": str(path)})
    if allow_unsigned and result.returncode == 3:
        return False
    if result.returncode or not result.stdout:
        raise ValueError("missing or invalid Windows signature")
    cert = base64.b64decode(result.stdout, validate=True)
    if hashlib.sha256(cert).hexdigest() != signer_pin("PURECLOUD_WINDOWS_SIGNER_SHA256"):
        raise ValueError("Windows certificate mismatch")
    if check("certificate", cert, private):
        raise ValueError("Windows certificate privacy")
    return True


def verify_android(path, version):
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools"
    tools = tools / os.environ.get("PURECLOUD_BUILD_TOOLS", "36.0.0")
    signer = tools / ("apksigner.bat" if os.name == "nt" else "apksigner")
    output = subprocess.check_output([str(signer), "verify", "--print-certs", str(path)],
                                     stderr=subprocess.PIPE)
    verify_android_signer(output)
    aapt = str(tools / ("aapt.exe" if os.name == "nt" else "aapt"))
    manifest = subprocess.check_output([aapt, "dump", "badging", str(path)]).decode("utf8", "replace")
    info = re.search(r"package: name='com\.cloudglass\.app' versionCode='(\d+)' versionName='([^']+)'", manifest)
    if not info or info[2] != version or int(info[1]) != int(os.environ["PURECLOUD_ANDROID_VERSION_CODE"]):
        raise ValueError("version")
    if not re.search(r"(?m)^native-code: 'arm64-v8a'\s*$", manifest) or "application-debuggable" in manifest:
        raise ValueError("architecture or debug flag")
    tree = subprocess.check_output([aapt, "dump", "xmltree", str(path), "AndroidManifest.xml"])
    verify_backup_policy(tree.decode("utf8", "replace"))


def verify_backup_policy(tree):
    # Check the merged APK manifest, including any overrides from build variants.
    flags = re.findall(r"(?m)^\s*A: android:allowBackup\(\w+\)=\(type 0x12\)(\w+)\s*$", tree)
    if flags != ["0x0"]:
        raise ValueError("Android backup must be explicitly disabled")
    for attr in ("fullBackupContent", "dataExtractionRules"):
        if not re.search(rf"(?m)^\s*A: android:{attr}\(\w+\)=@0x[0-9a-fA-F]+\s*$", tree):
            raise ValueError("missing Android backup rules")


def android_output(app):
    base = app / "gen/android/app/build/outputs/apk"
    candidates = [base / arch / "release" / f"app-{arch}-release.apk"
                  for arch in ("arm64", "universal")]
    found = [p for p in candidates if p.is_file()]
    if len(found) != 1:
        raise ValueError("expected one APK output from a fresh build")
    return found[0]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--unsigned-windows", action="store_true",
                        help="allow a portable ZIP with both executables explicitly unsigned")
    parser.add_argument("--offline-candidate", action="store_true",
                        help="separate local build with no configured update repository")
    args = parser.parse_args()
    rules = Path(os.environ["PURECLOUD_PRIVATE_RULES"]).resolve(strict=True)
    if rules.is_relative_to(ROOT):
        raise ValueError("private rules inside project")
    private = [s.strip() for s in rules.read_text("utf-8-sig").splitlines() if s.strip()]
    if not private or git("status", "--porcelain", "-uall").strip() or source(True, private)[1]:
        raise ValueError("source audit")
    version = versions()
    if args.offline_candidate and os.environ.get("PURECLOUD_PUBLIC_REPO", "").strip():
        raise ValueError("unexpected repository for offline build")
    meta = plan(version, "local/preview" if args.offline_candidate else release_repo())
    os.environ["PURECLOUD_ANDROID_VERSION_CODE"] = str(meta["code"])
    app = ROOT / "src-tauri"
    android = android_output(app)
    inputs = {"PureCloud.exe": app / "target/release/cloudglass.exe",
              "openlist.exe": app / "binaries/openlist.exe"}
    for path in [android, *inputs.values()]:
        if not path.resolve(strict=True).is_relative_to(ROOT) or path.is_symlink():
            raise ValueError("external file")
    out = ROOT / "out"
    if out.resolve() != out:
        raise ValueError("external output")
    out.mkdir(exist_ok=True)
    dest = out / (version + "-offline" if args.offline_candidate else version)
    if dest.exists():
        raise FileExistsError("already staged")
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        folder = Path(tmp) / "candidate"
        folder.mkdir()
        win, apk = [folder / name for name in meta["assets"]]
        shutil.copyfile(android, apk)
        verify_android(apk, version)
        with zipfile.ZipFile(win, "x", compression=zipfile.ZIP_DEFLATED) as z:
            for name, path in inputs.items():
                z.write(path, name)
        sums = []
        for file in (win, apk):
            count, hits = package(
                file, private, public_repo=None if args.offline_candidate else meta["repo"]
            )
            if hits:
                raise ValueError("payload rejected")
            print(file.name, count, "entries scanned")
            sums.append(f"{hashlib.sha256(file.read_bytes()).hexdigest()}  {file.name}\n")
        repo = meta["repo"].encode("ascii")
        with zipfile.ZipFile(apk) as z:
            if not args.offline_candidate and repo not in z.read("lib/arm64-v8a/libcloudglass_lib.so"):
                raise ValueError("Android update repository missing")
        signatures = set()
        with zipfile.ZipFile(win) as z:
            if not args.offline_candidate and repo not in z.read("PureCloud.exe"):
                raise ValueError("Windows update repository missing")
            for name in inputs:
                candidate = Path(tmp) / name
                candidate.write_bytes(z.read(name))
                signatures.add(verify_windows_signer(candidate, private, args.unsigned_windows))
        if len(signatures) != 1:
            raise ValueError("inconsistent Windows signatures")
        if False in signatures:
            print("UNSIGNED Windows ZIP. Disclose this in the release notes.")
        (folder / "SHA256SUMS.txt").write_text("".join(sums), encoding="ascii", newline="\n")
        folder.rename(dest)
    print("Local candidates only. Device acceptance and license review still required.")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print("BLOCK: cannot stage candidates", type(exc).__name__)
        sys.exit(1)
