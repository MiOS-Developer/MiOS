#!/usr/bin/bash
# AI-hint: One-shot generator for the MiOS fleet kernel-module signing keys ([build.module_signing]): a CA that each host MOK-enrolls once, plus a code-signing cert issued by it that signs out-of-tree modules at image build. Fedora kernels accept only CA certs from MOK (CONFIG_INTEGRITY_CA_MACHINE_KEYRING_MAX), so a single self-signed leaf no longer works.
# AI-related: usr/share/mios/mios.toml [build.module_signing], automation/lib/module-sign.sh, usr/share/mios/pki/
set -euo pipefail

KEY_DIR="${1:-/etc/pki/mios-module-signing}"
DAYS=3650

if [[ "$(id -u)" -ne 0 ]]; then echo "ERROR: run as root" >&2; exit 1; fi
if [[ -e "$KEY_DIR/ca.key" ]]; then
    echo "ERROR: $KEY_DIR/ca.key already exists. The CA is generated once: rotating it means every host" >&2
    echo "re-enrolls the new CA with mokutil. To rotate only the signing cert, issue a new one from this CA." >&2
    exit 1
fi
install -d -m 0700 "$KEY_DIR"
umask 077
cd "$KEY_DIR"

cat > ca.ext <<'EOF'
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
EOF
cat > signing.ext <<'EOF'
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = codeSigning
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
EOF

openssl req -new -newkey rsa:4096 -nodes -sha256 \
    -subj "/O=MiOS-Developer/CN=MiOS Module Signing CA" -keyout ca.key -out ca.csr
openssl x509 -req -in ca.csr -signkey ca.key -sha256 -days "$DAYS" -extfile ca.ext -out ca.crt
openssl req -new -newkey rsa:4096 -nodes -sha256 \
    -subj "/O=MiOS-Developer/CN=MiOS Module Signing" -keyout signing.key -out signing.csr
openssl x509 -req -in signing.csr -CA ca.crt -CAkey ca.key -CAcreateserial -sha256 \
    -days "$DAYS" -extfile signing.ext -out signing.crt
openssl x509 -in ca.crt -outform DER -out ca.der
openssl x509 -in signing.crt -outform DER -out signing.der
openssl verify -CAfile ca.crt signing.crt
chmod 0600 ca.key signing.key
chmod 0644 ca.der signing.der ca.crt signing.crt
rm -f ca.csr signing.csr

cat <<EOF
Keys in $KEY_DIR:
  ca.key        CA private key: keep offline on this box only
  signing.key   module signing key: the build secret
  ca.der        commit as usr/share/mios/pki/mios-module-ca.der
  signing.der   commit as usr/share/mios/pki/mios-module-signing.der
Build secret:  gh secret set MIOS_MODULE_SIGNING_KEY --repo <owner>/MiOS < $KEY_DIR/signing.key
Local build:   MIOS_MODULE_SIGNING_KEY_FILE=$KEY_DIR/signing.key just build
Per host once: mios-mok-enroll.service queues ca.der; confirm it in MokManager on the next boot
               (Secure Boot must be on for the kernel to trust it).
EOF
