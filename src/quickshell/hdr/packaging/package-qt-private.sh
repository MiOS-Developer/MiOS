#!/bin/bash
# AI-hint: Assembles the private Qt HDR canary package inside a verified isolated Fedora builder; installs nothing.
# Run only inside already verified isolated Fedora builder. No installation.
set -euo pipefail
stage=/receipts/qt-hdr-stage
recipe="$(cd -- "$(dirname -- "$0")" && pwd)"
test "$(uname -m)" = x86_64
test "$(rpm -E '%{fedora}')" = 45
test "$(rpm -q --qf '%{VERSION}-%{RELEASE}' qt6-qtbase-gui)" = 6.12.1-1.fc45
"$recipe/../../../../tools/lib/miosd.sh" mios-hdr-probe canary /receipts "$stage" "$recipe/verified-receipt.json"
sha256sum -c "$stage/sha256"
base=/rpmbuild/BUILD/qt6-qtbase-6.12.1-build/qtbase-everywhere-src-6.12.1
# Separate assembly artifacts from the exact completed native build.
topdir=$(mktemp -d /rpmbuild/mios-private-canary.XXXXXXXX)
mkdir -p "$topdir"/{SOURCES,SPECS,BUILD,BUILDROOT,RPMS,SRPMS}
echo "MIOS_QT_PRIVATE_CANARY_ASSEMBLY_DIR=$topdir"
payload=$(mktemp -d)
trap 'rm -rf -- "$payload"' EXIT
mkdir -p "$payload/lib" "$payload/plugins/platforms" "$payload/LICENSES"
install -m755 "$stage/lib/libQt6WaylandClient.so.6.12.1" "$payload/lib/"
install -m755 "$stage/plugins/platforms/libqwayland.so" "$payload/plugins/platforms/"
for license in LGPL-3.0-only.txt GPL-3.0-only.txt Qt-GPL-exception-1.0.txt; do
    install -m644 "$base/LICENSES/$license" "$payload/LICENSES/"
done
install -m644 "$recipe/verified-receipt.json" "$payload/CANARY-SCOPE.json"
(cd "$payload"; sha256sum lib/libQt6WaylandClient.so.6.12.1 plugins/platforms/libqwayland.so CANARY-SCOPE.json > SHA256SUMS)
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C "$payload" -cf - . | gzip -n > "$topdir/SOURCES/mios-qtwayland-hdr-private-6.12.1.tar.gz"
install -m644 "$recipe/mios-qtwayland-hdr-private.spec" "$topdir/SPECS/mios-qtwayland-hdr-private.spec"
rpmbuild -bb --define "_topdir $topdir" --define '_smp_ncpus_max 1' --define '_smp_mflags -j1' "$topdir/SPECS/mios-qtwayland-hdr-private.spec"
rpmbuild -bs --define "_topdir $topdir" "$topdir/SPECS/mios-qtwayland-hdr-private.spec"
p=$topdir/RPMS/x86_64/mios-qtwayland-hdr-private-6.12.1-1.mioshdr1.fc45.x86_64.rpm
rpmkeys --checksig --verbose "$p" > "$topdir/qt-private-rpm-digests.log" 2>&1 || :
grep -F 'Header SHA256 digest: OK' "$topdir/qt-private-rpm-digests.log"
grep -F 'Payload SHA256 digest: OK' "$topdir/qt-private-rpm-digests.log"
rpm -qp --provides "$p" | tee "$topdir/qt-private-rpm-provides.log"
if grep -F 'libQt6WaylandClient.so' "$topdir/qt-private-rpm-provides.log"; then
    echo "private package provides public Qt SONAME" >&2; exit 1
fi
rpm -qp --requires "$p" > "$topdir/qt-private-rpm-requires.log"
grep -F 'qt6-qtbase-gui(x86-64) = 6.12.1-1.fc45' "$topdir/qt-private-rpm-requires.log"
rpm -qpl "$p" > "$topdir/qt-private-rpm-files.log"
if grep -E '^/usr/lib64/(libQt|qt6/plugins)' "$topdir/qt-private-rpm-files.log"; then
    echo "private package writes a system Qt path" >&2; exit 1
fi
rpm -qp --scripts "$p" > "$topdir/qt-private-rpm-scripts.log"
test ! -s "$topdir/qt-private-rpm-scripts.log"
out=$(mktemp -d)
trap 'rm -rf -- "$payload" "$out"' EXIT
(cd "$out"; rpm2cpio "$p" | cpio --quiet -idm --no-absolute-filenames)
private="$out/usr/lib64/mios-qtwayland-hdr-private/6.12.1"
(cd "$private"; sha256sum -c SHA256SUMS)
cmp "$private/lib/libQt6WaylandClient.so.6.12.1" "$stage/lib/libQt6WaylandClient.so.6.12.1"
cmp "$private/plugins/platforms/libqwayland.so" "$stage/plugins/platforms/libqwayland.so"
cmp "$private/CANARY-SCOPE.json" "$recipe/verified-receipt.json"
sha256sum "$p" "$topdir/SRPMS/mios-qtwayland-hdr-private-6.12.1-1.mioshdr1.fc45.src.rpm" | tee "$topdir/qt-private-rpm.sha256"
echo MIOS_QT_PRIVATE_CANARY_RPM_VERIFIED_UNSIGNED_SDR_ABI_ONLY
