<!-- AI-hint: Gate for assembling the unsigned private Qt canary package on Fedora 45; not a production release. -->
# Exact private Fedora45 Qt canary package gate

This gate allows assembly of an unsigned private **SDR/ABI canary only** from
the two already-linked target binaries. It is not a production HDR release,
an installer, a system-wide Qt replacement, or a fleet configuration change.
The private library and QPA plugin are never normal RPM SONAME providers or
global plugin paths. The current opt-in default remains false.

The reviewed evidence is the X570 nested7 run: actual device/inode checks
mapped both candidate files; the stock and candidate clients presented real
Wayland SDR surfaces with receipt ABIs 0 and 1 respectively and no unsolicited
HDR epoch. The real linear capability probe reported actual=0, supported=0,
premul=1, epoch=1, assigned=0, rhi=4 and exited 21. This negative result is
intentional and must be retained. It does not establish a physical HDR result.

Review the immutable receipt archive by its SHA256 in verified-receipt.json;
extract into a private scratch directory. The gate validates the reviewed
individual receipt hashes, exact content, and candidate binary SHA256 values
before any RPM assembly. It rejects stale or modified logs, substituted
binaries, stock QPA leakage and any different linear result. A different
build requires a newly reviewed receipt manifest, not a relaxed check.

The original QtBase inputs were Fedora45's signed QtBase 6.12.1-1 source RPM
(SHA256 16db0cffcf7ad0a1c291ec4b940b5172f544973879b7598ac3c9636be3fdd792),
with the exact adjacent qtbase-6.12.1-wayland-color-receipt.patch applied.
The native target compile/link and separate ABI verification completed,
including dynamic-symbol and feature-header parity. Archive/source
provenance and matching Qt license files must be retained. Binary package
assembly requires the original isolated builder, exact reviewed files at
/receipts/qt-hdr-stage and receipts at /receipts, and the checked recipe
in its MiOS checkout with a built miosd (or MIOS_MIOSD_BIN naming one).
Run only after a separately authorized packaging resource window:

    bash package-qt-private.sh

It produces a private unsigned binary RPM and a prelinked-payload SRPM;
that SRPM is not the complete corresponding Qt source. Do not redistribute
the candidate without the applicable corresponding source and license
obligations satisfied. No installer, signing, or publication is performed
by this script. Inspection checks payload digests, exact library/plugin
bytes, private file paths, no scriptlets, no global SONAME Provides,
and exact stock Fedora package dependency.

Actual HDR acceptance requires a separate eligible physical compositor,
same-surface image-description/presentation, QRhi FP16 premultiplied alpha,
linear and SDR fallback tests on appropriate outputs, and a controlled
rollback. The package gate cannot authorize that deployment or claim it
has succeeded.
