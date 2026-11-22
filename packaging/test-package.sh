#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/packaging" "$work/bin" "$work/target/release" \
    "$work/crates/btm-ui/assets/icons" "$work/crates/btm-ui/assets/fonts"
cp packaging/package.sh packaging/bowsers_task_manager.desktop packaging/btm-helper.policy "$work/packaging/"
cp -a packaging/icons "$work/packaging/"
cp packaging/refresh-caches.sh "$work/packaging/"
cp crates/btm-ui/assets/icons/bowsers_task_manager.png "$work/crates/btm-ui/assets/icons/"
cp crates/btm-ui/assets/fonts/* "$work/crates/btm-ui/assets/fonts/"
for binary in bowsers_task_manager btm-cli btm-helper; do
    printf '#!/bin/sh\nexit 0\n' > "$work/target/release/$binary"
done
cat > "$work/bin/cargo" <<'MOCK'
#!/usr/bin/env bash
set -eu
case $1 in
    pkgid) echo "${PACKAGE_TEST_PKGID:-path+file:///test#0.1.0}" ;;
    build) ;;
    *) exit 1 ;;
esac
MOCK
cat > "$work/bin/fpm" <<'MOCK'
#!/usr/bin/env bash
set -eu
printf '%s\n' "$@" >> "$PACKAGE_TEST_LOG"
while (( $# )); do
    case $1 in
        --package) touch "$2"; shift ;;
        --chdir)
            test -x "$2/usr/bin/bowsers_task_manager"
            test -x "$2/usr/bin/btm-cli"
            test -x "$2/usr/libexec/btm/btm-helper"
            test -f "$2/usr/share/polkit-1/actions/dev.btm.helper.policy"
            shift ;;
    esac
    shift
done
MOCK
cat > "$work/bin/linuxdeploy" <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ $1 == --appdir ]]
[[ ${NO_STRIP:-} == 1 ]]
test ! -d "$2/usr/libexec/btm"
test ! -d "$2/usr/share/polkit-1"
test -f "$2/usr/share/applications/bowsers_task_manager.desktop"
test -f "$2/usr/share/icons/hicolor/256x256/apps/btm.png"
touch "$OUTPUT"
MOCK
for tool in bsdtar zstd; do
    printf '#!/bin/sh\nexit 1\n' > "$work/bin/$tool"
done
chmod +x "$work/bin/"*
export PATH="$work/bin:$PATH" PACKAGE_TEST_LOG="$work/fpm.log"
bash "$work/packaging/package.sh" all
arch=$(uname -m)
for suffix in deb rpm tar.gz; do
    test -f "$work/dist/btm-0.1.0-$arch.$suffix"
done
test -f "$work/dist/btm-0.1.0-1-$arch.pkg.tar.zst"
grep -qx pacman "$PACKAGE_TEST_LOG"
grep -qx zstd "$PACKAGE_TEST_LOG"
grep -qx vulkan-icd-loader "$PACKAGE_TEST_LOG"
tar -tzf "$work/dist/btm-0.1.0-$arch.tar.gz" | grep -q 'usr/share/applications/bowsers_task_manager.desktop'
cmp "$root/crates/btm-ui/assets/icons/bowsers_task_manager.png" \
    "$work/target/package/all/usr/share/icons/hicolor/512x512/apps/btm.png"
for size in 16 22 24 32 48 64 128 256 512; do
    test -f "$work/target/package/all/usr/share/icons/hicolor/${size}x${size}/apps/btm.png"
done
grep -qx -- --after-install "$PACKAGE_TEST_LOG"
grep -qx 'polkitd | policykit-1' "$PACKAGE_TEST_LOG"
grep -qx 'pkexec | policykit-1' "$PACKAGE_TEST_LOG"
awk 'prev == "--deb-recommends" && $0 == "libsystemd0" { found = 1 } prev == "--depends" && /^(libsystemd0|systemd-libs)$/ { bad = 1 } { prev = $0 } END { exit !(found && !bad) }' "$PACKAGE_TEST_LOG"
grep -qx polkit "$PACKAGE_TEST_LOG"
PACKAGE_TEST_PKGID='path+file:///test#btm-ui@0.1.0' bash "$work/packaging/package.sh" tar
for invalid in '' unknown 'deb rpm'; do
    if bash "$work/packaging/package.sh" "$invalid" >/dev/null 2>&1; then
        echo "Invalid package format accepted: $invalid" >&2
        exit 1
    fi
done
if bash "$work/packaging/package.sh" deb rpm >/dev/null 2>&1; then
    echo 'Extra package argument accepted' >&2
    exit 1
fi
echo 'Packaging smoke tests passed (external packagers mocked)'
