"""Shared release metadata. No credentials, downloads, Git writes or publication."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
VERSION_FILES = {
    "package.json": r'(?m)^  "version": "([^"]+)"',
    "src-tauri/tauri.conf.json": r'(?m)^  "version": "([^"]+)"',
    "src-tauri/Cargo.toml": r'(?m)^version = "([^"]+)"',
    "src-tauri/Cargo.lock": r'(?m)^name = "cloudglass"\nversion = "([^"]+)"',
}


def code(version):
    if not re.fullmatch(r"(0|[1-9][0-9]{0,3})(?:\.(0|[1-9][0-9]{0,2})){2}", version):
        raise ValueError("use major.minor.patch with minor and patch below 1000")
    major, minor, patch = map(int, version.split("."))
    value = major * 1000000 + minor * 1000 + patch
    if not 1 <= value <= 2100000000:
        raise ValueError("invalid Android version code")
    return value


def versions(root=ROOT, new=None):
    entries = []
    for filename, pattern in VERSION_FILES.items():
        path = root / filename
        if path.is_symlink() or not path.resolve().is_relative_to(root.resolve()):
            raise ValueError("unexpected path")
        content = path.read_text("utf8")
        matches = list(re.finditer(pattern, content))
        if len(matches) != 1:
            raise ValueError("missing or ambiguous version field")
        entries.append((path, content, matches[0]))
    old = entries[0][2][1]
    if any(m[1] != old for _, _, m in entries):
        raise ValueError("inconsistent versions")
    code(old)
    if new is not None:
        if code(new) <= code(old):
            raise ValueError("version must increase")
        for path, text, m in entries:
            path.write_bytes((text[:m.start(1)] + new + text[m.end(1):]).encode())
    return new or old


def repository(value):
    value = value.strip()
    match = re.fullmatch(r"(?:https://github\.com/|git@github\.com:)([^/]+/[^/]+?)(?:\.git)?/?", value)
    if match:
        value = match[1]
    if not re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,37}[a-zA-Z0-9])?/[a-zA-Z0-9_-][a-zA-Z0-9._-]{0,99}", value):
        raise ValueError("expected a public GitHub repository")
    if value.endswith((".", ".git")) or ".." in value:
        raise ValueError("unexpected repository name")
    return value


def release_repo():
    explicit = os.environ.get("PURECLOUD_PUBLIC_REPO", "").strip()
    if explicit:
        return repository(explicit)
    if os.environ.get("GITHUB_ACTIONS") == "true":
        return repository(os.environ["GITHUB_REPOSITORY"])
    origin = subprocess.run(["git", "remote", "get-url", "origin"], cwd=ROOT, capture_output=True, text=True)
    if origin.returncode or not origin.stdout.startswith(("https://github.com/", "git@github.com:")):
        raise ValueError("set PURECLOUD_PUBLIC_REPO or use a public GitHub origin")
    return repository(origin.stdout)


def plan(version, repo):
    tag = "v" + version
    files = [f"PureCloud-{version}-{suffix}" for suffix in ("win64.zip", "arm64.apk")]
    return {"version": version, "code": code(version), "tag": tag, "repo": repository(repo),
            "assets": files, "urls": [f"https://github.com/{repository(repo)}/releases/download/{tag}/{n}" for n in files]}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["check", "bump", "plan"])
    parser.add_argument("version", nargs="?")
    args = parser.parse_args()
    if (args.action == "bump") != bool(args.version):
        parser.error("only bump takes a version")
    version = versions(new=args.version)
    if args.action == "plan":
        print(json.dumps(plan(version, release_repo())))
    else:
        print(f"PureCloud {version} Android {code(version)}")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, ValueError, OSError) as exc:
        print(str(exc) if isinstance(exc, ValueError) else "Release metadata unavailable", file=sys.stderr)
        sys.exit(1)
