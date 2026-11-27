#!/usr/bin/env bash
# Prepare and start a local GreenMail IMAP/SMTP server with TLS for the
# integration tests (crates/easymail-core/tests/greenmail.rs) on Linux.
# Same setup as scripts/integration-server.ps1 (Windows).
#
# Nothing is installed system-wide. Everything goes to target/it-tools:
#   * GreenMail standalone jar (Maven Central, SHA-1 checked),
#   * Java: $JAVA, else `java` on PATH, else a portable Temurin JRE 21
#     (Adoptium, SHA-256 checked),
#   * a throwaway test CA and a "localhost" server certificate (openssl).
# The test CA is trusted only by builds with the `integration-tests` feature.
#
# Ports (127.0.0.1): IMAPS 3993, SMTPS 3465, POP3S 3995, API 8080; unencrypted POP3 3110,
# IMAP 3143 and SMTP 3025 (only for the tests of ADR 0011).
# Test users: jan@example.test / heslo-jan, eva@example.test / heslo-eva.
#
#   scripts/integration-server.sh          # prepare + start
#   scripts/integration-server.sh --stop   # stop
set -euo pipefail

GREENMAIL_VERSION=2.1.15
ROOT="$(cd "$(dirname "$0")/.." && pwd)/target/it-tools"
TLS="$ROOT/tls"
JAR_NAME="greenmail-standalone-$GREENMAIL_VERSION.jar"
JAR="$ROOT/$JAR_NAME"


if [[ "${1:-}" == "--stop" ]]; then
    if pkill -f "$JAR_NAME" 2>/dev/null; then echo "GreenMail stopped."; else echo "GreenMail is not running."; fi
    exit 0
fi

mkdir -p "$ROOT" "$TLS"

sha() { # algorithm file
    if command -v "${1}sum" >/dev/null; then "${1}sum" "$2" | cut -d' ' -f1; else openssl dgst "-$1" "$2" | awk '{print $NF}'; fi
}

# --- GreenMail jar
if [[ ! -f "$JAR" ]]; then
    base="https://repo1.maven.org/maven2/com/icegreen/greenmail-standalone/$GREENMAIL_VERSION/$JAR_NAME"
    curl -fsSL "$base" -o "$JAR.part"
    expected="$(curl -fsSL "$base.sha1" | cut -c1-40)"
    [[ "$(sha sha1 "$JAR.part")" == "$expected" ]] || { echo "GreenMail checksum mismatch" >&2; exit 1; }
    mv "$JAR.part" "$JAR"
fi

# --- Java
JAVA="${JAVA:-}"
if [[ -z "$JAVA" ]]; then JAVA="$(find "$ROOT" -path '*/bin/java' -type f 2>/dev/null | head -1)"; fi
if [[ -z "$JAVA" ]] && command -v java >/dev/null; then JAVA="$(command -v java)"; fi
if [[ -z "$JAVA" ]]; then
    meta="$(curl -fsSL 'https://api.adoptium.net/v3/assets/latest/21/hotspot?architecture=x64&image_type=jre&os=linux&vendor=eclipse')"
    link="$(printf '%s' "$meta" | grep -o '"link": *"[^"]*\.tar\.gz"' | head -1 | sed 's/.*"\(http[^"]*\)"/\1/')"
    sum="$(printf '%s' "$meta" | grep -o '"checksum": *"[0-9a-f]\{64\}"' | head -1 | grep -o '[0-9a-f]\{64\}')"
    curl -fsSL "$link" -o "$ROOT/jre.tar.gz"
    [[ "$(sha sha256 "$ROOT/jre.tar.gz")" == "$sum" ]] || { echo "JRE checksum mismatch" >&2; exit 1; }
    tar -xzf "$ROOT/jre.tar.gz" -C "$ROOT"
    JAVA="$(find "$ROOT" -path '*/bin/java' -type f | head -1)"
fi

# --- Test CA and server certificate (valid 30 days, regenerated when missing)
if [[ ! -f "$TLS/server.p12" ]]; then
    (
        cd "$TLS"
        printf '[req]\ndistinguished_name = dn\n[dn]\n' > openssl.cnf
        export OPENSSL_CONF=openssl.cnf MSYS_NO_PATHCONV=1  # relative: also works in Git Bash
        printf 'basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost\n' > server.ext
        openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 30 -subj "/CN=EasyMail Test CA" \
            -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
        openssl req -newkey rsa:2048 -nodes -keyout server.key -out server.csr -subj "/CN=localhost" 2>/dev/null
        openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out server.pem -days 30 \
            -extfile server.ext 2>/dev/null
        openssl pkcs12 -export -in server.pem -inkey server.key -certfile ca.pem -out server.p12 \
            -passout pass:changeit -name greenmail
    )
fi

# --- Start
if pgrep -f "$JAR_NAME" >/dev/null 2>&1; then
    echo "GreenMail already running."
else
    nohup "$JAVA" -Dgreenmail.setup.test.all -Dgreenmail.hostname=127.0.0.1 \
        -Dgreenmail.users=jan:heslo-jan@example.test,eva:heslo-eva@example.test -Dgreenmail.users.login=email \
        "-Dgreenmail.tls.keystore.file=$TLS/server.p12" -Dgreenmail.tls.keystore.password=changeit \
        -jar "$JAR" > "$ROOT/greenmail.log" 2>&1 < /dev/null &
    disown || true
    for _ in $(seq 60); do
        if (exec 3<>/dev/tcp/127.0.0.1/3993) 2>/dev/null; then break; fi
        sleep 0.5
    done
    (exec 3<>/dev/tcp/127.0.0.1/3993) 2>/dev/null || { echo "GreenMail did not start; see $ROOT/greenmail.log" >&2; exit 1; }
    echo "GreenMail $GREENMAIL_VERSION running."
fi

cat <<EOF

Run the tests with:
  export EASYMAIL_TEST_CA_PEM='$TLS/ca.pem'
  export EASYMAIL_IT_SERVER_P12='$TLS/server.p12'
  cargo test -p easymail-core --features integration-tests --test greenmail
EOF
