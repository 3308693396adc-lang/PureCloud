"""Check staged sources or public artifacts without logging matched values."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[1]
FORBIDDEN = re.compile(
    r"(?i)(^|/)(?:data|release|db_backups|webview2|tsnet_state|\.git|logs?|node_modules|\.tmp|\.cache)(/|$)"
    r"|(^|/)(?:\.env(?:\..*)?|local\.properties|(?:key|keystore|signing)\.properties|credentials\.dpapi|(?:video_)?cookies?\.(?:txt|json)|baidu_auth\.json|cloudglass_config\.json|companion_bridge\.json)(?:$|\.)"
    r"|\.(?:sqlite\d*|db|jks|pem|key|p12|pfx|p8|pkcs12|cer|crt|der|keystore|dpapi|presync|cgvault|log|bak|dmp|pdb|tsnet|lineage)(?:$|[.-])"
)
# PFX v3 starts with two ASN.1 sequences around the version and ContentInfo OID.
DER_SEQUENCE = rb"\x30(?:[\x00-\x7f]|\x81.|\x82..|\x83...|\x84....)"
SIGNALS = {
    "private key": rb"-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED |DSA )?PRIVATE KEY-----",
    "Java keystore": rb"^(?:\xfe\xed\xfe\xed|\xce\xce\xce\xce)\x00\x00\x00[\x01\x02]",
    "PKCS12": (rb"(?s)^" + DER_SEQUENCE + rb"\x02\x01\x03" + DER_SEQUENCE
               + rb"\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07[\x01\x02]"),
    "signing credentials": (rb"(?im)^[ \t]*(?:PURECLOUD_KEY(?:STORE)?_PASSWORD|storePassword|keyPassword)"
                            rb"[ \t]*[=:][ \t]*(?!(?:resolvedStorePassword|resolvedKeyPassword)[ \t]*\r?$)"
                            rb"[^ \t\r\n]+"),
    "access token": rb"(?<![\w])(?:gh[pousr]_[\w]{30,}|github_pat_[\w]{35,}|sk-(?:proj-)?[\w-]{25,}|(?:AKIA|ASIA)[0-9A-Z]{16}|tskey-\w+-[\w-]{18,}|GOCSPX-[\w-]{18,}|AIza[\w-]{35}|eyJ[\w-]{14,}\.eyJ[\w-]{10,}\.[\w-]{14,})",
    "credential": rb"(?i)(?:bduss|__puus|sessionid|stoken|refresh_token|access_token|api_key|client_secret|authkey)[\x22\x27]?\s*[:=]\s*[\x22\x27][\w+/.=-]{22,}",
    "personal email": rb"(?i)\b[a-z0-9_.+-]+@(?:gmail|outlook|hotmail|yahoo|qq|foxmail|icloud|163|126)\.(?:com|cn|net)\b",
    "database": rb"SQLite format 3\x00..[\x01\x02][\x01\x02]\x00\x40\x20\x20",
    "profile path": rb"(?i)[a-z]:[\\/]+users[\\/]+(?!demo[/\\]|[.]{3})[\w.-]{3,}[\\/]",
}
LIMIT = 256 * 1024 * 1024


def check(name, data, private=(), *, public_repo=None, source_file=False):
    hits = []
    if FORBIDDEN.search(name):
        hits.append("forbidden path")
    # Only this exact checked-in set of upstream copyright notices contains
    # third-party author addresses. Always check private identifiers below.
    reviewed = (name == "LICENSES/THIRD-PARTY.txt" and
                hashlib.sha256(data).hexdigest() == "e6b21e288dc6e537e5bb1715573ed41e5292211bc175541e355b5f8290b6733a")
    # Approve one exact public contact line in the root source README only.
    # Package entries and explicit private identifiers never use this exception.
    email_data = data
    if source_file and name == "README.md":
        for line in re.finditer(rb"(?m)^[^\r\n]+", data):
            if hashlib.sha256(line.group()).hexdigest() == "8633ae0e4f7ffb331a6f2677e7f49961d5f1d4adec88032206aeae10f57fb49e":
                email_data = data[:line.start()] + data[line.end():]
                break
    for label, pattern in SIGNALS.items():
        if reviewed and label == "personal email":
            continue
        if re.search(pattern, email_data if label == "personal email" else data):
            hits.append(label)
    # Keep explicit identity checks independent of the email exceptions.
    # Only the approved, literal update target may share an identifier with a private rule.
    scoped = data
    if public_repo and name in {"PureCloud.exe", "lib/arm64-v8a/libcloudglass_lib.so"}:
        from release import repository
        if repository(public_repo) != public_repo:
            raise ValueError("noncanonical update target")
        # The updater and the installed-version source link can be compiled separately.
        scoped = data.replace(public_repo.encode("ascii"), b"\x00", 2)
    for value in private:
        haystack = scoped if public_repo and value in public_repo else data
        if value in name or any(value.encode(enc) in haystack for enc in ("utf8", "utf-16le")):
            hits.append("private identifier")
            break
    return hits


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def source(index, private):
    names = git("ls-files", "-z", "-c" if index else "-co", "--exclude-standard").split(b"\0")[:-1]
    if not names:
        raise ValueError("empty source set")
    modes = {e.split(b"\t", 1)[1]: e.split(b" ", 1)[0]
             for e in git("ls-files", "-s", "-z").split(b"\0") if e}
    hits = []
    if index:
        blobs = subprocess.Popen(["git", "cat-file", "--batch"], cwd=ROOT,
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        for i, raw in enumerate(names, 1):
            name = raw.decode()
            path = ROOT / name
            if (modes.get(raw, b"100644") not in (b"100644", b"100755") or
                    FORBIDDEN.search(name) or re.search(r"(?i)\.(?:apk|exe|dll|so|zip|msi|aab|7z)$", name)):
                hits.append((i, ["forbidden source entry"]))
                continue
            if index:
                if "\n" in name or "\r" in name:
                    raise ValueError("unsupported path")
                blobs.stdin.write(b":" + raw + b"\n")
                blobs.stdin.flush()
                _, kind, size = blobs.stdout.readline().split()
                if kind != b"blob" or int(size) > LIMIT:
                    raise ValueError("unsupported object")
                data = blobs.stdout.read(int(size))
                if len(data) != int(size) or blobs.stdout.read(1) != b"\n":
                    raise ValueError("short read")
            else:
                if path.is_symlink() or not path.resolve().is_relative_to(ROOT) or path.stat().st_size > LIMIT:
                    raise ValueError("unsupported source file")
                data = path.read_bytes()
            if reasons := check(name, data, private, source_file=True):
                hits.append((i, reasons))
    finally:
        if index:
            blobs.stdin.close()
            if blobs.wait():
                raise ValueError("git read failed")
    return len(names), hits


def package(path, private, *, public_repo=None):
    if not private:
        raise ValueError("external identity rules required")
    if not re.fullmatch(r"PureCloud-\d+\.\d+\.\d+-(win64\.zip|arm64\.apk)", path.name):
        raise ValueError("unexpected package name")
    hits = []
    with zipfile.ZipFile(path) as archive:
        entries = archive.infolist()
        # Android resource shrinking generates distinct, case-sensitive res/ names.
        # Check them in place; never extract the APK to a case-insensitive path.
        def key(name):
            if path.suffix == ".apk" and name.startswith("res/"):
                return name
            return name.lower()
        names = {key(item.filename) for item in entries}
        if len(names) != len(entries) or sum(e.file_size for e in entries) > 512 * 1024**2:
            raise ValueError("duplicate entries or oversize archive")
        if path.suffix == ".zip":
            if names != {"purecloud.exe", "openlist.exe"}:
                raise ValueError("unexpected Windows archive entries")
        elif not {"androidmanifest.xml", "classes.dex", "lib/arm64-v8a/libcloudglass_lib.so",
                  "lib/arm64-v8a/libopenlist.so", "lib/arm64-v8a/libtsbridge.so"} <= names:
            raise ValueError("incomplete APK")
        for i, entry in enumerate(entries, 1):
            name = entry.filename
            if (entry.file_size > LIMIT or entry.flag_bits & 1 or name.startswith("/") or
                    "\\" in name or ":" in name or ".." in name.split("/") or
                    (entry.external_attr >> 16) & 0o170000 == 0o120000):
                raise ValueError("unsafe archive entry")
            data = archive.read(entry)
            if name.lower().endswith(".exe") and not data.startswith(b"MZ"):
                raise ValueError("invalid Windows executable")
            if name.lower().endswith(".so"):
                # Verify ELF64 little-endian and EM_AARCH64, even if the path claims arm64.
                if (not name.startswith("lib/arm64-v8a/") or
                        not data.startswith(b"\x7fELF\x02\x01") or data[18:20] != b"\xb7\x00"):
                    raise ValueError("invalid Android library or architecture")
            if reasons := check(name, data, private, public_repo=public_repo):
                hits.append((i, reasons))
    return len(entries), hits


def main():
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--index", action="store_true")
    mode.add_argument("--package", type=Path)
    args = parser.parse_args()
    private = []
    if filename := os.getenv("PURECLOUD_PRIVATE_RULES"):
        path = Path(filename).resolve()
        if path.is_relative_to(ROOT):
            raise ValueError("private rules must be outside the repository")
        private = [s.strip() for s in path.read_text("utf-8-sig").splitlines() if s.strip()]
    count, hits = package(args.package, private) if args.package else source(args.index, private)
    if hits:
        for i, reasons in hits[:20]:
            print("BLOCK", i, ", ".join(reasons))
        return 1
    print("PASS", count, "entries")
    if args.package:
        print("SHA256", hashlib.sha256(args.package.read_bytes()).hexdigest())
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print("BLOCK: incomplete scan", type(exc).__name__)
        sys.exit(2)
