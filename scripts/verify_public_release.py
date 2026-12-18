"""Read-only local and optional anonymous GitHub Releases acceptance checks."""
import argparse
import hashlib
import json
from pathlib import Path
import sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from release import plan, release_repo, versions


def expected(meta):
    prefix = "PureCloud-" + meta["version"]
    return [*meta["assets"], prefix + "-source.zip", prefix + "-third-party-source.zip"]


def digest(stream, limit):
    checksum = hashlib.sha256()
    total = 0
    while chunk := stream.read(1024 * 1024):
        total += len(chunk)
        if total > limit:
            raise ValueError("Unexpected download size")
        checksum.update(chunk)
    if total != limit or not total:
        raise ValueError("Incomplete or empty file")
    return checksum.hexdigest()


def verify_folder(folder, meta):
    names = expected(meta)
    paths = [folder / name for name in names + ["SHA256SUMS.txt"]]
    if set(folder.iterdir()) != set(paths) or any(p.is_symlink() or not p.is_file() for p in paths):
        raise ValueError("Expected exactly four files and the checksum list")
    result = {}
    for path in paths:
        size = path.stat().st_size
        with path.open("rb") as stream:
            result[path.name] = (size, digest(stream, size))
    sums = paths[-1].read_text("ascii").splitlines()
    if sorted(sums) != sorted(f"{result[n][1]}  {n}" for n in names):
        raise ValueError("Local checksum mismatch")
    return result


def verify_latest(info, meta, files):
    if (info.get("tag_name") != meta["tag"] or info.get("draft") is not False
            or info.get("prerelease") is not False):
        raise ValueError("Latest stable release does not match this version")
    assets = info["assets"]
    if len(assets) != len(files) or {a["name"] for a in assets} != set(files):
        raise ValueError("Release assets are incomplete or unexpected")
    for asset in assets:
        name = asset["name"]
        if asset["state"] != "uploaded" or asset["size"] != files[name][0]:
            raise ValueError("Release asset is incomplete")


def get(url):
    return urlopen(Request(url, headers={"User-Agent": "PureCloud-Release-Check"}), timeout=45)


def verify_public(meta, files):
    repo, tag = meta["repo"], meta["tag"]
    endpoint = f"https://api.github.com/repos/{repo}/releases/latest"
    with get(endpoint) as response:
        raw = response.read(1024 * 1024 + 1)
        if response.geturl() != endpoint or len(raw) > 1024 * 1024:
            raise ValueError("Release metadata is incompatible with the client")
    verify_latest(json.loads(raw), meta, files)
    for name, (size, checksum) in files.items():
        with get(f"https://github.com/{repo}/releases/download/{tag}/{name}") as response:
            if not response.geturl().startswith("https://") or digest(response, size) != checksum:
                raise ValueError("Published content differs from local files")
        print("Verified", name)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("folder", type=Path)
    parser.add_argument("--online", action="store_true",
                        help="also check latest release and download all assets without credentials")
    args = parser.parse_args()
    meta = plan(versions(), release_repo() if args.online else "local/preview")
    files = verify_folder(args.folder, meta)
    print("Local release verified", meta["tag"])
    if args.online:
        verify_public(meta, files)


if __name__ == "__main__":
    try:
        main()
    except HTTPError as exc:
        sys.exit(f"Public release request failed (HTTP {exc.code})")
    except (ValueError, KeyError, TypeError, OSError) as exc:
        sys.exit(str(exc) if type(exc) is ValueError else "Cannot verify this release")
