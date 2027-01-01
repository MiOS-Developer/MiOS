# AI-hint: RPM spec of the private Qt Wayland HDR canary files; never a normal provider of the Qt libraries.
Name: mios-qtwayland-hdr-private
Version: 6.12.1
Release: 1.mioshdr1%{?dist}
Summary: Isolated MiOS Qt Wayland HDR receipt ABI canary files
License: LGPL-3.0-only OR GPL-3.0-only WITH Qt-GPL-exception-1.0
URL: https://github.com/mios-developer/MiOS
Source0: mios-qtwayland-hdr-private-6.12.1.tar.gz
ExclusiveArch: x86_64
Requires: qt6-qtbase%{?_isa} = 6.12.1-1.fc45
Requires: qt6-qtbase-gui%{?_isa} = 6.12.1-1.fc45
# Preserve the exact proven binary bytes. These are already linked and validated.
%global debug_package %{nil}
%global _build_id_links none
%global __brp_strip %{nil}
%global __brp_strip_comment_note %{nil}
%global __brp_strip_static_archive %{nil}
# Private candidates must never satisfy ordinary system-wide SONAME dependencies.
%global __provides_exclude_from ^%{_libdir}/mios-qtwayland-hdr-private/.*$

%description
Isolated candidate Wayland client library and QPA plugin from the pinned Fedora
QtBase 6.12.1 source with the reviewed MiOS per-surface native color receipt
patch. These files are not selected globally, do not replace Qt packages, and
require an explicitly scoped isolated canary. Reviewed native nested tests
prove SDR/ABI only; linear capability was unsupported and failed closed.
No HDR feature is enabled by installing this package. This prelinked private
recipe is not a redistributable Qt source-package replacement.

%prep
%setup -q -c -T -a 0
sha256sum -c SHA256SUMS

%build
# Native source target was built separately from the signed Fedora SRPM.

%install
p=%{buildroot}%{_libdir}/mios-qtwayland-hdr-private/%{version}
install -D -m0755 lib/libQt6WaylandClient.so.6.12.1 "$p/lib/libQt6WaylandClient.so.6.12.1"
ln -s libQt6WaylandClient.so.6.12.1 "$p/lib/libQt6WaylandClient.so.6"
install -D -m0755 plugins/platforms/libqwayland.so "$p/plugins/platforms/libqwayland.so"
install -m0644 SHA256SUMS CANARY-SCOPE.json "$p/"

%check
cd %{buildroot}%{_libdir}/mios-qtwayland-hdr-private/%{version}
sha256sum -c SHA256SUMS

%files
%license LICENSES/LGPL-3.0-only.txt LICENSES/GPL-3.0-only.txt LICENSES/Qt-GPL-exception-1.0.txt
%dir %{_libdir}/mios-qtwayland-hdr-private
%{_libdir}/mios-qtwayland-hdr-private/%{version}/

%changelog
* Wed Dec 23 2026 MiOS Development - 6.12.1-1.mioshdr1
- Isolated candidate package recipe; production default remains unchanged.
