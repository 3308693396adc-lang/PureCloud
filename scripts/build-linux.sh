#!/usr/bin/env bash
# Build PureCloud Linux amd64 release in a fresh native Linux directory (ext4),
# never mutating or polluting the Windows checkout's target directory.
set -euo pipefail

if [[ $# -lt 4 ]]; then
  echo "Usage: $0 <build_code> <prebuilt_openlist> <prebuilt_tsbridge> <out_deb> [evidence_dir]" >&2
  exit 1
fi

build_code="$1"
prebuilt_openlist="$2"
prebuilt_tsbridge="$3"
out_deb="$4"
evidence_dir="${5:-}"

[[ "$build_code" =~ ^[1-9][0-9]*$ ]] || { echo "Invalid build_code: $build_code" >&2; exit 1; }
[[ "$(dpkg --print-architecture)" == "amd64" ]] || { echo "Expected amd64 dpkg host" >&2; exit 1; }

repo=$(cd "$(dirname "$0")/.." && pwd)

for cmd in rustc cargo gcc g++ pkg-config dpkg-deb dpkg-shlibdeps file ldd strip; do
  command -v "$cmd" >/dev/null || { echo "Missing required command: $cmd" >&2; exit 1; }
done

for pkg in gtk+-3.0 webkit2gtk-4.1 ayatana-appindicator3-0.1 librsvg-2.0; do
  pkg-config --exists "$pkg" || { echo "Missing pkg-config development package: $pkg" >&2; exit 1; }
done

for bin in "$prebuilt_openlist" "$prebuilt_tsbridge"; do
  [[ -f "$bin" ]] || { echo "Missing prebuilt Linux binary: $bin" >&2; exit 1; }
  file "$bin" | grep -q 'ELF 64-bit.*x86-64' || { echo "Not a 64-bit x86-64 ELF: $bin" >&2; exit 1; }
done

[[ -f "$repo/dist/index.html" ]] || { echo "Missing production frontend dist/index.html (run pnpm build first)" >&2; exit 1; }

version_base=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1], encoding='utf-8'))['version'])" "$repo/src-tauri/tauri.conf.json")
deb_version="${version_base}+${build_code}"

mkdir -p /var/tmp
work=$(mktemp -d /var/tmp/purecloud-linux.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT

mkdir -p "$work/project/src-tauri" "$work/bins"
cp "$prebuilt_openlist" "$work/bins/openlist"
cp "$prebuilt_tsbridge" "$work/bins/tsbridge"
chmod 0755 "$work/bins/openlist" "$work/bins/tsbridge"

cp "$repo/package.json" "$work/project/"
cp -R "$repo/dist" "$work/project/dist"
cp -R "$repo/tsbridge" "$work/project/tsbridge"
cp "$repo/src-tauri/Cargo.toml" "$repo/src-tauri/Cargo.lock" "$repo/src-tauri/build.rs" "$repo/src-tauri/tauri.conf.json" "$work/project/src-tauri/"
cp -R "$repo/src-tauri/capabilities" "$work/project/src-tauri/capabilities"
cp -R "$repo/src-tauri/icons" "$work/project/src-tauri/icons"
cp -R "$repo/src-tauri/src" "$work/project/src-tauri/src"
if [[ -d "$repo/src-tauri/gen/schemas" ]]; then
  mkdir -p "$work/project/src-tauri/gen"
  cp -R "$repo/src-tauri/gen/schemas" "$work/project/src-tauri/gen/schemas"
fi
if [[ -d "$repo/../contracts/golden_fixtures" ]]; then
  cp -R "$repo/../contracts/golden_fixtures" "$work/golden_fixtures"
  export PURE_SERIES_GOLDEN_DIR="$work/golden_fixtures"
fi

cd "$work/project"

# Configure fast crates.io sparse mirror fallback if not already configured
export CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse
if [[ ! -f "${CARGO_HOME:-$HOME/.cargo}/config.toml" ]]; then
  export CARGO_SOURCE_CRATES_IO_REPLACE_WITH=tuna
  export CARGO_SOURCE_TUNA_REGISTRY="sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/"
fi

# Use a persistent native ext4 Cargo target cache inside /var/tmp (never /tmp tmpfs or Windows checkout)
export CARGO_TARGET_DIR="${PURECLOUD_LINUX_TARGET_DIR:-/var/tmp/purecloud-linux-cargo-target}"
export TMPDIR="/var/tmp"
mkdir -p "$CARGO_TARGET_DIR"

echo "[PureCloud Linux] Running native Linux Rust unit test suite..."
CARGO_PROFILE_DEV_DEBUG=0 cargo test --manifest-path src-tauri/Cargo.toml --lib --bins

echo "[PureCloud Linux] Building release Tauri binary (custom-protocol + bundled tsbridge)..."
export PURECLOUD_PREBUILT_TSBRIDGE="$work/bins/tsbridge"
cargo build --manifest-path src-tauri/Cargo.toml --release --features custom-protocol --bin purecloud

app_bin="$CARGO_TARGET_DIR/release/purecloud"
[[ -x "$app_bin" ]] || { echo "Missing compiled release binary: $app_bin" >&2; exit 1; }
file "$app_bin" | grep -q 'ELF 64-bit.*x86-64' || { echo "Compiled app_bin is not 64-bit x86-64 ELF" >&2; exit 1; }

# Verify embedded application identifier and production frontend bundle inside ELF
python3 - "$app_bin" <<'PY'
import pathlib, sys
blob = pathlib.Path(sys.argv[1]).read_bytes()
assert b"com.cloudglass.app" in blob, "Missing com.cloudglass.app identifier in Linux binary"
assert b"assets/index-" in blob, "Missing embedded production frontend assets in Linux binary"
print("[PureCloud Linux] Embedded frontend & identifier verified.")
PY

echo "[PureCloud Linux] Staging Debian package layout..."
pkg="$work/pkg"
mkdir -p \
  "$pkg/DEBIAN" \
  "$pkg/opt/purecloud" \
  "$pkg/usr/bin" \
  "$pkg/usr/share/applications" \
  "$pkg/usr/share/pixmaps" \
  "$pkg/usr/share/icons/hicolor/32x32/apps" \
  "$pkg/usr/share/icons/hicolor/128x128/apps" \
  "$pkg/usr/share/icons/hicolor/256x256/apps" \
  "$work/debian"

install -m 0755 "$app_bin" "$pkg/opt/purecloud/purecloud"
install -m 0755 "$work/bins/openlist" "$pkg/opt/purecloud/openlist"
ln -s ../../opt/purecloud/purecloud "$pkg/usr/bin/purecloud"

install -m 0644 "$work/project/src-tauri/icons/32x32.png" "$pkg/usr/share/icons/hicolor/32x32/apps/purecloud.png"
install -m 0644 "$work/project/src-tauri/icons/128x128.png" "$pkg/usr/share/icons/hicolor/128x128/apps/purecloud.png"
install -m 0644 "$work/project/src-tauri/icons/128x128@2x.png" "$pkg/usr/share/icons/hicolor/256x256/apps/purecloud.png"
install -m 0644 "$work/project/src-tauri/icons/128x128@2x.png" "$pkg/usr/share/pixmaps/purecloud.png"

cat >"$pkg/usr/share/applications/purecloud.desktop" <<'DESKTOP'
[Desktop Entry]
Name=PureCloud
GenericName=Cloud File Manager
Comment=Pure Series Cross-Cloud File, Sync & Media Hub
Type=Application
Exec=/opt/purecloud/purecloud %U
Icon=purecloud
Terminal=false
Categories=Network;FileTransfer;Utility;AudioVideo;
StartupWMClass=purecloud
DESKTOP

if find "$pkg" \( -iname '*.gguf' -o -iname '*.db' -o -iname '*.sqlite*' -o -iname '*.key' -o -iname '*.pem' -o -iname '*.jks' -o -iname '*.keystore' -o -iname '*cookies*' -o -iname '*cloudglass_config.json' \) -print -quit | grep -q .; then
  echo "Unexpected sensitive/user data in Linux package payload" >&2
  exit 1
fi

cat >"$work/debian/control" <<'SOURCE'
Source: purecloud
Section: net
Priority: optional
Maintainer: PureCloud <purecloud@localhost>

Package: purecloud
Architecture: amd64
Description: PureCloud cross-cloud file, sync and media hub
SOURCE

ldd "$pkg/opt/purecloud/purecloud" >"$work/ldd.log"
if grep -q 'not found' "$work/ldd.log"; then
  cat "$work/ldd.log" >&2
  echo "Unresolved dynamic library in purecloud binary" >&2
  exit 1
fi

deps=$(cd "$work" && dpkg-shlibdeps -O --ignore-missing-info "$pkg/opt/purecloud/purecloud")
[[ "$deps" == shlibs:Depends=*libwebkit2gtk-4.1* ]] || { echo "Expected libwebkit2gtk-4.1 in shlibs: $deps" >&2; exit 1; }
[[ "$deps" == shlibs:Depends=*libgtk-3* ]] || { echo "Expected libgtk-3 in shlibs: $deps" >&2; exit 1; }

cat >"$pkg/DEBIAN/control" <<CONTROL
Package: purecloud
Version: $deb_version
Architecture: amd64
Section: net
Priority: optional
Maintainer: PureCloud <purecloud@localhost>
Depends: ${deps#shlibs:Depends=}, xdg-utils, ca-certificates
Recommends: fonts-noto-cjk, zenity, ffmpeg
Description: PureCloud cross-cloud file, sync and media hub
 Pure Series cross-cloud manager with embedded OpenList core and userspace Tailscale sync.
CONTROL

dpkg-deb -Zxz --root-owner-group --build "$pkg" "$work/purecloud.deb"
test "$(dpkg-deb -f "$work/purecloud.deb" Version)" = "$deb_version"

dpkg-deb -x "$work/purecloud.deb" "$work/extracted"
diff -qr --no-dereference "$pkg/opt" "$work/extracted/opt"
test -x "$work/extracted/usr/bin/purecloud"

if [[ -n "$evidence_dir" ]]; then
  mkdir -p "$evidence_dir"
  cp "$work/ldd.log" "$evidence_dir/linux-ldd.log"
  dpkg-deb -I "$work/purecloud.deb" >"$evidence_dir/deb-info.txt"
  dpkg-deb -c "$work/purecloud.deb" >"$evidence_dir/deb-contents.txt"
fi

mkdir -p "$(dirname "$out_deb")"
cp "$work/purecloud.deb" "${out_deb}.tmp"
cmp "$work/purecloud.deb" "${out_deb}.tmp"
mv "${out_deb}.tmp" "$out_deb"
echo "[PureCloud Linux] Successfully built $out_deb (Version: $deb_version)"
