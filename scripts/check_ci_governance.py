"""Run the shared source checks against the PureCloud checkout used by CI."""

import argparse
from pathlib import Path
import subprocess
import sys


def check(governance_root: Path) -> int:
    root = governance_root.resolve()
    guards = (root / "scripts/slop_guard.py", root / "scripts/test_quality_guard.py")
    required = (
        root / "PureCloud/src-tauri/Cargo.toml",
        root / "contracts/test_integrity_lock.json",
        *guards,
    )
    missing = [file for file in required if not file.is_file()]
    if missing:
        print("Shared checks require the governance and PureCloud checkouts:", file=sys.stderr)
        for file in missing:
            print(f"  Missing {file}", file=sys.stderr)
        return 1

    for guard in guards:
        print(f"Running {guard.name} for PureCloud", flush=True)
        result = subprocess.run(
            [sys.executable, "-X", "utf8", "-B", str(guard), "--root", str(root), "--project", "cloud"],
            check=False,
        )
        if result.returncode:
            return result.returncode if result.returncode > 0 else 1
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("governance_root", type=Path)
    raise SystemExit(check(parser.parse_args().governance_root))
