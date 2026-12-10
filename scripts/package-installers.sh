#!/usr/bin/env bash
# RustCode native installers for Linux and macOS (Phase 12 M3).
#
# Takes the bundle produced by scripts/package.sh (dist/rustcode-<version>-<os>-<arch>/ with
# bin/, resources/, ext-host-js/) and builds, into dist/installers/:
#   Linux: .deb (dpkg-deb), .rpm (rpmbuild), .AppImage (appimagetool)
#   macOS: RustCode.app (optionally universal via lipo) and a .dmg (hdiutil)
# plus SHA256SUMS. Nothing is compiled here.
#
# Signing is optional and driven by environment variables (CI secrets); unsigned builds succeed
# and say so:
#   Linux:  LINUX_GPG_KEY (ASCII-armored private key), LINUX_GPG_PASSPHRASE
#   macOS:  MACOS_SIGNING_IDENTITY, MACOS_CERT_BASE64 + MACOS_CERT_PASSWORD (.p12 to import),
#           APPLE_ID + APPLE_TEAM_ID + APPLE_APP_PASSWORD (notarization)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
DIST_DIR="${REPO_ROOT}/dist"
OUT_DIR="${DIST_DIR}/installers"
VERSION=""
BUNDLE_DIR=""
LIPO_WITH=""
FORMATS=""

print_usage() {
    cat <<'EOF'
Usage: package-installers.sh [options]

Options:
  -v, --version <ver>       Version (default: crates/rustcode-app/Cargo.toml)
  -b, --bundle-dir <dir>    Bundle from package.sh (default: dist/rustcode-<ver>-<os>-<arch>)
  -o, --out-dir <dir>       Output directory (default: dist/installers)
  -f, --formats <list>      Comma list: deb,rpm,appimage (Linux) / app,dmg (macOS); default all
      --lipo-with <dir>     macOS: second-arch bundle to merge into a universal binary
  -h, --help                Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        -h|--help) print_usage; exit 0 ;;
        -v|--version) VERSION="$2"; shift 2 ;;
        -b|--bundle-dir) BUNDLE_DIR="$2"; shift 2 ;;
        -o|--out-dir) OUT_DIR="$2"; shift 2 ;;
        -f|--formats) FORMATS="$2"; shift 2 ;;
        --lipo-with) LIPO_WITH="$2"; shift 2 ;;
        *) echo "Error: unknown option '$1'" >&2; print_usage >&2; exit 2 ;;
    esac
done

if [ -z "${VERSION}" ]; then
    VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "${REPO_ROOT}/crates/rustcode-app/Cargo.toml" | head -n 1)"
fi
if [ -z "${VERSION}" ]; then
    echo "Error: could not determine version" >&2
    exit 1
fi

ARCH="${RUSTCODE_PACKAGE_ARCH:-$(uname -m)}"
case "$(uname -s)" in
    Linux) OS="linux" ;;
    Darwin) OS="darwin" ;;
    *) echo "Error: package-installers.sh supports Linux and macOS; use package-installers.ps1 on Windows" >&2; exit 2 ;;
esac
if [ -z "${BUNDLE_DIR}" ]; then
    BUNDLE_DIR="${DIST_DIR}/rustcode-${VERSION}-${OS}-${ARCH}"
fi
if [ ! -x "${BUNDLE_DIR}/bin/rustcode" ]; then
    echo "Error: ${BUNDLE_DIR}/bin/rustcode not found; run scripts/package.sh --build first" >&2
    exit 1
fi
# rpmbuild changes directory, so a relative --bundle-dir would not resolve.
BUNDLE_DIR="$(cd "${BUNDLE_DIR}" && pwd)"
if [ -z "${FORMATS}" ]; then
    if [ "${OS}" = "linux" ]; then FORMATS="deb,rpm,appimage"; else FORMATS="app,dmg"; fi
fi
want() { case ",${FORMATS}," in *",$1,"*) return 0 ;; *) return 1 ;; esac; }

mkdir -p "${OUT_DIR}"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rustcode-installers.XXXXXX")"
trap 'rm -rf "${WORK_DIR}"' EXIT
ICON_SVG="${REPO_ROOT}/resources/icons/rustcode.svg"
ICON_DIR="${WORK_DIR}/icons"
mkdir -p "${ICON_DIR}"
cp "${ICON_SVG}" "${ICON_DIR}/rustcode.svg"
PRODUCED=()

# Render rustcode-<size>.png from the SVG with whatever rasterizer the runner has.
render_png() {
    local size="$1" out="$2"
    if command -v rsvg-convert >/dev/null 2>&1; then
        rsvg-convert -w "${size}" -h "${size}" "${ICON_SVG}" -o "${out}"
    elif command -v magick >/dev/null 2>&1; then
        magick -background none -density 384 "${ICON_SVG}" -resize "${size}x${size}" "${out}"
    elif command -v convert >/dev/null 2>&1; then
        convert -background none -density 384 "${ICON_SVG}" -resize "${size}x${size}" "${out}"
    elif [ "${OS}" = "darwin" ] && command -v qlmanage >/dev/null 2>&1 && command -v sips >/dev/null 2>&1; then
        local ql_dir="${WORK_DIR}/ql"
        mkdir -p "${ql_dir}"
        if [ ! -f "${ql_dir}/rustcode.svg.png" ]; then
            qlmanage -t -s 1024 -o "${ql_dir}" "${ICON_SVG}" >/dev/null 2>&1 || return 1
        fi
        sips -z "${size}" "${size}" "${ql_dir}/rustcode.svg.png" --out "${out}" >/dev/null
    else
        return 1
    fi
}

ICONS_OK=true
for size in 16 32 48 64 128 256 512 1024; do
    if ! render_png "${size}" "${ICON_DIR}/rustcode-${size}.png" 2>/dev/null; then
        ICONS_OK=false
        break
    fi
done
if [ "${ICONS_OK}" != "true" ]; then
    echo "warning: no SVG rasterizer (rsvg-convert, ImageMagick, qlmanage) found; PNG/ICNS icons skipped" >&2
    rm -f "${ICON_DIR}"/rustcode-*.png
fi

# ----------------------------------------------------------------------------------------------
# Linux
# ----------------------------------------------------------------------------------------------
install_linux_icons() {
    local root="$1"
    install -D -m 0644 "${ICON_SVG}" "${root}/usr/share/icons/hicolor/scalable/apps/rustcode.svg"
    for size in 16 32 48 64 128 256 512; do
        if [ -f "${ICON_DIR}/rustcode-${size}.png" ]; then
            install -D -m 0644 "${ICON_DIR}/rustcode-${size}.png" \
                "${root}/usr/share/icons/hicolor/${size}x${size}/apps/rustcode.png"
        fi
    done
}

build_deb() {
    if ! command -v dpkg-deb >/dev/null 2>&1; then
        echo "warning: dpkg-deb not found; skipping .deb" >&2
        return 0
    fi
    local deb_arch
    case "${ARCH}" in
        x86_64) deb_arch="amd64" ;;
        aarch64|arm64) deb_arch="arm64" ;;
        *) deb_arch="${ARCH}" ;;
    esac
    local root="${WORK_DIR}/deb"
    mkdir -p "${root}/DEBIAN" "${root}/opt/rustcode" "${root}/usr/bin" "${root}/usr/share/applications"
    cp -a "${BUNDLE_DIR}/bin" "${BUNDLE_DIR}/resources" "${BUNDLE_DIR}/ext-host-js" "${root}/opt/rustcode/"
    ln -s /opt/rustcode/bin/rustcode "${root}/usr/bin/rustcode"
    if [ -f "${BUNDLE_DIR}/bin/rustcode-server" ]; then
        ln -s /opt/rustcode/bin/rustcode-server "${root}/usr/bin/rustcode-server"
    fi
    install -m 0644 "${REPO_ROOT}/resources/rustcode.desktop" "${root}/usr/share/applications/rustcode.desktop"
    install_linux_icons "${root}"
    local size_kb
    size_kb="$(du -sk "${root}/opt" | cut -f1)"
    sed -e "s/@VERSION@/${VERSION}/" -e "s/@DEB_ARCH@/${deb_arch}/" -e "s/@INSTALLED_SIZE_KB@/${size_kb}/" \
        "${REPO_ROOT}/packaging/linux/control.in" > "${root}/DEBIAN/control"
    local out="${OUT_DIR}/rustcode_${VERSION}_${deb_arch}.deb"
    dpkg-deb --build --root-owner-group "${root}" "${out}"
    PRODUCED+=("${out}")
}

build_rpm() {
    if ! command -v rpmbuild >/dev/null 2>&1; then
        echo "warning: rpmbuild not found; skipping .rpm" >&2
        return 0
    fi
    local top="${WORK_DIR}/rpm"
    mkdir -p "${top}/BUILD" "${top}/RPMS" "${top}/SOURCES" "${top}/SPECS" "${top}/SRPMS" "${top}/BUILDROOT"
    # RPM versions cannot contain '-'; pre-release suffixes use '~' so they sort before the release.
    local rpm_version="${VERSION//-/\~}"
    rpmbuild -bb \
        --define "_topdir ${top}" \
        --define "rustcode_version ${rpm_version}" \
        --define "rustcode_bundle ${BUNDLE_DIR}" \
        --define "rustcode_icons ${ICON_DIR}" \
        "${REPO_ROOT}/packaging/linux/rustcode.spec"
    local rpm
    while IFS= read -r rpm; do
        cp "${rpm}" "${OUT_DIR}/"
        PRODUCED+=("${OUT_DIR}/$(basename "${rpm}")")
    done < <(find "${top}/RPMS" -name '*.rpm' -type f)
}

build_appimage() {
    local tool="${APPIMAGETOOL:-}"
    if [ -z "${tool}" ] && command -v appimagetool >/dev/null 2>&1; then
        tool="$(command -v appimagetool)"
    fi
    if [ -z "${tool}" ]; then
        echo "warning: appimagetool not found (set APPIMAGETOOL); skipping .AppImage" >&2
        return 0
    fi
    local appdir="${WORK_DIR}/RustCode.AppDir"
    mkdir -p "${appdir}/usr/lib/rustcode"
    cp -a "${BUNDLE_DIR}/bin" "${BUNDLE_DIR}/resources" "${BUNDLE_DIR}/ext-host-js" "${appdir}/usr/lib/rustcode/"
    install -m 0755 "${REPO_ROOT}/packaging/linux/AppRun" "${appdir}/AppRun"
    install -m 0644 "${REPO_ROOT}/resources/rustcode.desktop" "${appdir}/rustcode.desktop"
    if [ -f "${ICON_DIR}/rustcode-256.png" ]; then
        install -m 0644 "${ICON_DIR}/rustcode-256.png" "${appdir}/rustcode.png"
    else
        install -m 0644 "${ICON_SVG}" "${appdir}/rustcode.svg"
    fi
    install -D -m 0644 "${REPO_ROOT}/packaging/linux/dev.rustcode.RustCode.metainfo.xml" \
        "${appdir}/usr/share/metainfo/dev.rustcode.RustCode.appdata.xml"
    local out="${OUT_DIR}/RustCode-${VERSION}-${ARCH}.AppImage"
    # CI runners have no FUSE; extract-and-run avoids mounting the tool's own AppImage.
    ARCH="${ARCH}" APPIMAGE_EXTRACT_AND_RUN=1 "${tool}" --no-appstream "${appdir}" "${out}"
    PRODUCED+=("${out}")
}

gpg_sign_linux() {
    if [ -z "${LINUX_GPG_KEY:-}" ]; then
        echo "note: LINUX_GPG_KEY not set; Linux packages are unsigned"
        return 0
    fi
    export GNUPGHOME="${WORK_DIR}/gnupg"
    mkdir -p "${GNUPGHOME}"
    chmod 700 "${GNUPGHOME}"
    printf '%s\n' "${LINUX_GPG_KEY}" | gpg --batch --import
    local artifact
    for artifact in "${PRODUCED[@]}"; do
        if [ -n "${LINUX_GPG_PASSPHRASE:-}" ]; then
            gpg --batch --yes --pinentry-mode loopback --passphrase "${LINUX_GPG_PASSPHRASE}" \
                --armor --detach-sign "${artifact}"
        else
            gpg --batch --yes --armor --detach-sign "${artifact}"
        fi
    done
    echo "Signed Linux packages with detached GPG signatures (.asc)"
}

# ----------------------------------------------------------------------------------------------
# macOS
# ----------------------------------------------------------------------------------------------
APP_DIR="${WORK_DIR}/RustCode.app"
KEYCHAIN=""

macos_prepare_keychain() {
    if [ -z "${MACOS_SIGNING_IDENTITY:-}" ] || [ -z "${MACOS_CERT_BASE64:-}" ]; then
        return 0
    fi
    KEYCHAIN="${WORK_DIR}/signing.keychain-db"
    local kc_pass
    kc_pass="$(openssl rand -hex 16)"
    printf '%s' "${MACOS_CERT_BASE64}" | base64 --decode > "${WORK_DIR}/cert.p12"
    security create-keychain -p "${kc_pass}" "${KEYCHAIN}"
    security set-keychain-settings -lut 21600 "${KEYCHAIN}"
    security unlock-keychain -p "${kc_pass}" "${KEYCHAIN}"
    security import "${WORK_DIR}/cert.p12" -k "${KEYCHAIN}" -P "${MACOS_CERT_PASSWORD:-}" \
        -T /usr/bin/codesign -T /usr/bin/security
    security set-key-partition-list -S apple-tool:,apple: -s -k "${kc_pass}" "${KEYCHAIN}" >/dev/null
    security list-keychains -d user -s "${KEYCHAIN}" $(security list-keychains -d user | tr -d '"')
    rm -f "${WORK_DIR}/cert.p12"
}

macos_codesign() {
    local target="$1"
    if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
        local kc_args=()
        if [ -n "${KEYCHAIN}" ]; then kc_args=(--keychain "${KEYCHAIN}"); fi
        codesign --force --options runtime --timestamp \
            --entitlements "${REPO_ROOT}/packaging/macos/entitlements.plist" \
            ${kc_args[@]+"${kc_args[@]}"} --sign "${MACOS_SIGNING_IDENTITY}" "${target}"
    else
        codesign --force --sign - "${target}"
    fi
}

build_app() {
    rm -rf "${APP_DIR}"
    mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources/bin"
    sed -e "s/@VERSION@/${VERSION}/g" "${REPO_ROOT}/packaging/macos/Info.plist.in" > "${APP_DIR}/Contents/Info.plist"
    local bin
    for bin in rustcode rustcode-server; do
        if [ ! -f "${BUNDLE_DIR}/bin/${bin}" ]; then
            continue
        fi
        if [ -n "${LIPO_WITH}" ]; then
            if [ ! -f "${LIPO_WITH}/bin/${bin}" ]; then
                echo "Error: --lipo-with bundle is missing bin/${bin}: ${LIPO_WITH}/bin/${bin}" >&2
                exit 1
            fi
            lipo -create "${BUNDLE_DIR}/bin/${bin}" "${LIPO_WITH}/bin/${bin}" -output "${APP_DIR}/Contents/MacOS/${bin}"
        else
            cp "${BUNDLE_DIR}/bin/${bin}" "${APP_DIR}/Contents/MacOS/${bin}"
        fi
        chmod +x "${APP_DIR}/Contents/MacOS/${bin}"
    done
    # The app resolves `<exe>/../Resources/...` for resources and the extension host script.
    cp -R "${BUNDLE_DIR}/resources/." "${APP_DIR}/Contents/Resources/"
    cp -R "${BUNDLE_DIR}/ext-host-js" "${APP_DIR}/Contents/Resources/ext-host-js"
    install -m 0755 "${REPO_ROOT}/packaging/macos/rustcode-cli.sh" "${APP_DIR}/Contents/Resources/bin/rustcode"
    if [ -f "${ICON_DIR}/rustcode-1024.png" ] && command -v iconutil >/dev/null 2>&1; then
        local iconset="${WORK_DIR}/rustcode.iconset"
        mkdir -p "${iconset}"
        for size in 16 32 128 256 512; do
            cp "${ICON_DIR}/rustcode-${size}.png" "${iconset}/icon_${size}x${size}.png"
            local double=$((size * 2))
            cp "${ICON_DIR}/rustcode-${double}.png" "${iconset}/icon_${size}x${size}@2x.png" 2>/dev/null \
                || cp "${ICON_DIR}/rustcode-${size}.png" "${iconset}/icon_${size}x${size}@2x.png"
        done
        iconutil -c icns "${iconset}" -o "${APP_DIR}/Contents/Resources/rustcode.icns"
    fi

    macos_prepare_keychain
    macos_codesign "${APP_DIR}/Contents/MacOS/rustcode-server" 2>/dev/null || true
    macos_codesign "${APP_DIR}/Contents/MacOS/rustcode"
    macos_codesign "${APP_DIR}"
    if [ -z "${MACOS_SIGNING_IDENTITY:-}" ]; then
        echo "note: MACOS_SIGNING_IDENTITY not set; RustCode.app is ad-hoc signed (not notarizable)"
    fi
    codesign --verify --deep --strict "${APP_DIR}"

    if want app; then
        local out="${OUT_DIR}/RustCode-${VERSION}-macos-${ARCH}.app.zip"
        if [ -n "${LIPO_WITH}" ]; then out="${OUT_DIR}/RustCode-${VERSION}-macos-universal.app.zip"; fi
        ditto -c -k --keepParent "${APP_DIR}" "${out}"
        PRODUCED+=("${out}")
    fi
}

build_dmg() {
    if [ ! -d "${APP_DIR}" ]; then
        build_app
    fi
    local stage="${WORK_DIR}/dmg"
    mkdir -p "${stage}"
    cp -R "${APP_DIR}" "${stage}/"
    ln -s /Applications "${stage}/Applications"
    local suffix="${ARCH}"
    if [ -n "${LIPO_WITH}" ]; then suffix="universal"; fi
    local out="${OUT_DIR}/RustCode-${VERSION}-macos-${suffix}.dmg"
    rm -f "${out}"
    hdiutil create -volname "RustCode" -srcfolder "${stage}" -ov -format UDZO "${out}"
    if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
        local kc_args=()
        if [ -n "${KEYCHAIN}" ]; then kc_args=(--keychain "${KEYCHAIN}"); fi
        codesign --force --timestamp ${kc_args[@]+"${kc_args[@]}"} --sign "${MACOS_SIGNING_IDENTITY}" "${out}"
        if [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ] && [ -n "${APPLE_APP_PASSWORD:-}" ]; then
            xcrun notarytool submit "${out}" --apple-id "${APPLE_ID}" --team-id "${APPLE_TEAM_ID}" \
                --password "${APPLE_APP_PASSWORD}" --wait
            xcrun stapler staple "${out}"
        else
            echo "note: APPLE_ID/APPLE_TEAM_ID/APPLE_APP_PASSWORD not set; DMG is signed but not notarized"
        fi
    fi
    PRODUCED+=("${out}")
}

if [ "${OS}" = "linux" ]; then
    if want deb; then build_deb; fi
    if want rpm; then build_rpm; fi
    if want appimage; then build_appimage; fi
    if [ "${#PRODUCED[@]}" -gt 0 ]; then gpg_sign_linux; fi
else
    if want app || want dmg; then build_app; fi
    if want dmg; then build_dmg; fi
    if [ -n "${KEYCHAIN}" ]; then security delete-keychain "${KEYCHAIN}" || true; fi
fi

if [ "${#PRODUCED[@]}" -eq 0 ]; then
    echo "Error: no installers were produced (formats: ${FORMATS})" >&2
    exit 1
fi

(
    cd "${OUT_DIR}"
    names=()
    for artifact in "${PRODUCED[@]}"; do names+=("$(basename "${artifact}")"); done
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "${names[@]}" >> SHA256SUMS
    else
        shasum -a 256 "${names[@]}" >> SHA256SUMS
    fi
)

echo "==> Installers written to ${OUT_DIR}:"
for artifact in "${PRODUCED[@]}"; do
    echo "    $(basename "${artifact}") ($(wc -c < "${artifact}" | tr -d '[:space:]') bytes)"
done
