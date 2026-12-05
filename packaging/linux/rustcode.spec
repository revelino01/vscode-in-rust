# RustCode RPM spec (Phase 12 M3).
#
# Built by scripts/package-installers.sh with:
#   rpmbuild -bb --define "_topdir <dir>" --define "rustcode_version <x.y.z>"
#            --define "rustcode_bundle <bundle dir>" --define "rustcode_icons <icons dir>"
# The bundle dir is the folder produced by scripts/package.sh (prebuilt binaries); nothing is
# compiled here.

%global debug_package %{nil}
%global __strip /bin/true

Name:           rustcode
Version:        %{rustcode_version}
Release:        1%{?dist}
Summary:        High-performance Rust rewrite of Visual Studio Code
License:        MIT
URL:            https://github.com/revelino01/vscode-in-rust
Requires:       gtk3, webkit2gtk4.1, libxkbcommon, libxkbcommon-x11, alsa-lib, git
Recommends:     nodejs >= 18
AutoReqProv:    no

%description
RustCode is a code editor that keeps VS Code's look, keybindings, settings schema and
extension ecosystem while running on a native Rust core (winit + wgpu rendering,
piece-table buffers, Node.js extension host).

%install
mkdir -p %{buildroot}/opt/rustcode %{buildroot}%{_bindir} %{buildroot}%{_datadir}/applications
cp -a %{rustcode_bundle}/bin %{rustcode_bundle}/resources %{rustcode_bundle}/ext-host-js %{buildroot}/opt/rustcode/
ln -s /opt/rustcode/bin/rustcode %{buildroot}%{_bindir}/rustcode
ln -s /opt/rustcode/bin/rustcode-server %{buildroot}%{_bindir}/rustcode-server
install -m 0644 %{rustcode_bundle}/share/applications/rustcode.desktop %{buildroot}%{_datadir}/applications/rustcode.desktop
grep -q 'x-scheme-handler/rustcode' %{buildroot}%{_datadir}/applications/rustcode.desktop || sed -i 's|^MimeType=\(.*\)$|MimeType=\1x-scheme-handler/rustcode;x-scheme-handler/rustcode-insiders;|' %{buildroot}%{_datadir}/applications/rustcode.desktop
for size in 16 32 48 64 128 256 512; do
  if [ -f %{rustcode_icons}/rustcode-${size}.png ]; then
    install -D -m 0644 %{rustcode_icons}/rustcode-${size}.png %{buildroot}%{_datadir}/icons/hicolor/${size}x${size}/apps/rustcode.png
  fi
done
install -D -m 0644 %{rustcode_icons}/rustcode.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/rustcode.svg

%files
/opt/rustcode
%{_bindir}/rustcode
%{_bindir}/rustcode-server
%{_datadir}/applications/rustcode.desktop
%{_datadir}/icons/hicolor/*/apps/rustcode.*
