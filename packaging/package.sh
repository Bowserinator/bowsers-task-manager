#!/usr/bin/env bash
set -euo pipefail

format=${1:-}
if (( $# != 1 )) || [[ ! $format =~ ^(deb|rpm|pacman|tar|all)$ ]]; then
    echo 'Usage: cargo xtask package <deb|rpm|pacman|tar|all>' >&2
    exit 1
fi

cd "$(dirname "$0")/.."
root=$PWD
for tool in cargo tar install; do
    command -v "$tool" >/dev/null || { echo "Missing packaging tool: $tool" >&2; exit 1; }
done
if [[ $format == deb || $format == rpm || $format == pacman || $format == all ]]; then
    command -v fpm >/dev/null || { echo 'Install FPM first: gem install --user-install fpm' >&2; exit 1; }
fi
if [[ $format == pacman || $format == all ]]; then
    for tool in bsdtar zstd; do
        command -v "$tool" >/dev/null || { echo "Missing packaging tool: $tool" >&2; exit 1; }
    done
fi

version=$(cargo pkgid -p btm-ui)
version=${version##*#}
version=${version##*@}
arch=$(uname -m)
out="$root/dist"
stage="$root/target/package/$format"
# Packages are always optimized release builds. Drop environment overrides that
# could turn the release profile back into a debug-like one.
while IFS= read -r var; do unset "$var"; done < <(compgen -e | grep -E '^CARGO_PROFILE_' || true)
unset CARGO_INCREMENTAL
cargo build --release --locked --target-dir "$root/target" -p btm-ui -p btm-cli -p btm-helper
rm -rf "$stage"
mkdir -p "$stage" "$out"
install -Dm755 target/release/bowsers_task_manager "$stage/usr/bin/bowsers_task_manager"
install -Dm755 target/release/btm-cli "$stage/usr/bin/btm-cli"
install -Dm755 target/release/btm-helper "$stage/usr/libexec/btm/btm-helper"
install -Dm644 packaging/bowsers_task_manager.desktop "$stage/usr/share/applications/bowsers_task_manager.desktop"
# Panels, title bars and docks ask the icon theme for small sizes (16-48 px), so ship real
# per-size PNGs. The 512 px source goes in the 512x512 directory that matches its real size.
for size in 16 22 24 32 48 64 128 256; do
    install -Dm644 "packaging/icons/${size}x${size}/btm.png" "$stage/usr/share/icons/hicolor/${size}x${size}/apps/btm.png"
done
install -Dm644 crates/btm-ui/assets/icons/bowsers_task_manager.png "$stage/usr/share/icons/hicolor/512x512/apps/btm.png"
# The UI looks its fonts up by family name, so they are installed system-wide next to the app.
for font in crates/btm-ui/assets/fonts/*.ttf; do
    install -Dm644 "$font" "$stage/usr/share/fonts/bowsers-task-manager/$(basename "$font")"
done
install -Dm644 crates/btm-ui/assets/fonts/DejaVu-LICENSE.txt "$stage/usr/share/doc/bowsers-task-manager/DejaVu-LICENSE.txt"
install -Dm644 packaging/btm-helper.policy "$stage/usr/share/polkit-1/actions/dev.btm.helper.policy"

for kind in deb rpm pacman tar; do
    [[ $format == "$kind" || $format == all ]] || continue
    case $kind in
        deb|rpm|pacman)
            filename="btm-${version}-${arch}.$kind"
            options=()
            if [[ $kind == deb ]]; then
                deps=(--depends libc6 --depends libstdc++6 --depends libgcc-s1
                    --depends libfontconfig1 --depends libfreetype6 --deb-recommends libsystemd0
                    --depends libxkbcommon0 --depends libwayland-client0 --depends libegl1
                    --depends libgl1 --depends libvulkan1 --depends fontconfig --depends libx11-6 --depends libx11-xcb1
                    --depends libxcb1 --depends libxcursor1 --depends libxi6 --depends libxkbcommon-x11-0
                    --depends "polkitd | policykit-1" --depends "pkexec | policykit-1")
            elif [[ $kind == rpm ]]; then
                deps=(--depends fontconfig --depends freetype
                    --depends libxkbcommon --depends libwayland-client --depends mesa-libEGL
                    --depends mesa-libGL --depends vulkan-loader --depends polkit)
            else
                deps=(--depends glibc --depends gcc-libs --depends fontconfig --depends freetype2
                    --depends libxkbcommon --depends libxkbcommon-x11
                    --depends wayland --depends libglvnd --depends vulkan-icd-loader
                    --depends libx11 --depends libxcb --depends libxcursor --depends libxi
                    --depends polkit)
                options=(--pacman-compression zstd --iteration 1)
                filename="btm-${version}-1-${arch}.pkg.tar.zst"
            fi
            fpm --force -s dir -t "$kind" --name btm --version "$version" --architecture native \
                --description "Bowser's Task Manager for Linux" --license Unspecified \
                --after-install packaging/refresh-caches.sh --after-remove packaging/refresh-caches.sh \
                --package "$out/$filename" "${options[@]}" --chdir "$stage" "${deps[@]}" usr
            ;;
        tar)
            tar -C "$stage" -czf "$out/btm-${version}-${arch}.tar.gz" usr
            ;;
    esac
done
printf 'Packages written to %s\n' "$out"
