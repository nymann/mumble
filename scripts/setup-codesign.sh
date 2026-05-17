#!/usr/bin/env bash
# Create a self-signed code-signing identity (`mumble-dev`) in the user's
# login keychain, with user-domain code-signing trust. This identity is used
# by scripts/sign-and-run.sh on every `cargo run` so the binary's designated
# requirement (and therefore its TCC grants for Input Monitoring and
# Accessibility) stays stable across rebuilds.
#
# Idempotent: skips work if the identity already exists.
set -euo pipefail

NAME=mumble-dev
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if security find-identity -p codesigning -v | grep -q "\"$NAME\""; then
    echo "code-signing identity '$NAME' already present; nothing to do."
    exit 0
fi

DIR="$HOME/.local/share/mumble-codesign"
mkdir -p "$DIR"
cd "$DIR"

cat > cert.cnf <<'EOF'
[req]
distinguished_name = dn
prompt = no
x509_extensions = v3
[dn]
CN = mumble-dev
[v3]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
EOF

openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout key.pem -out cert.pem \
    -days 3650 -config cert.cnf 2>/dev/null

# macOS `security import` rejects OpenSSL 3's default PKCS#12 ciphers/MAC.
# Force the legacy SHA1/3DES combo it accepts.
openssl pkcs12 -export \
    -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg SHA1 \
    -inkey key.pem -in cert.pem \
    -name "$NAME" -out "$NAME.p12" -passout pass:tmp

security import "$NAME.p12" -k "$KEYCHAIN" -P tmp -T /usr/bin/codesign

echo "Adding user-domain code-signing trust (Keychain may prompt for your password)..."
security add-trusted-cert -r trustRoot -p codeSign -k "$KEYCHAIN" cert.pem

echo "Done. Verifying:"
security find-identity -p codesigning -v | grep "$NAME"
