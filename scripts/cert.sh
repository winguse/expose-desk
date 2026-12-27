#!/bin/sh
# Makes a certificate for bundle.sh, one time. With the same certificate for each build, macOS keeps
# the permissions of the app. Only this Mac uses it, and nothing trusts it.
set -eu
name="expose-desk local"
keychain=$(security login-keychain | tr -d ' "')

if security find-certificate -c "$name" "$keychain" >/dev/null 2>&1; then
  exit
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/config" <<END
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $name
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
END
# The openssl of macOS, because other versions make files that `security` cannot read.
/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$tmp/config" \
  -keyout "$tmp/key" -out "$tmp/cert" 2>/dev/null
/usr/bin/openssl pkcs12 -export -inkey "$tmp/key" -in "$tmp/cert" -out "$tmp/p12" -passout pass:x
security import "$tmp/p12" -k "$keychain" -f pkcs12 -P x -T /usr/bin/codesign
# The old permissions belong to the old signature. They look active, but do not work.
for service in ScreenCapture Accessibility; do
  tccutil reset $service io.github.winguse.expose-desk
done
touch "$(dirname "$0")/bundle.sh" # the next build must sign again
echo "Made the certificate \"$name\". Allow the permissions one last time after the next build."
