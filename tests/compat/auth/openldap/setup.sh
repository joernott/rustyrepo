#!/bin/sh
# Build-time setup: TLS certificates, memberOf overlay, test entries.
set -eu
mkdir -p /certs && cd /certs
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Rustyrepo Test CA" \
    -keyout ca.key -out ca.pem -addext "basicConstraints=critical,CA:true" -addext "keyUsage=keyCertSign"
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout server.key -out server.csr
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n' > ext
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 -extfile ext -out server.pem
chown openldap:openldap server.key && chmod 0640 server.key

install -d -o openldap -g openldap /run/slapd
slapd -u openldap -g openldap -h "ldapi:///" -d 0 &
PID=$!
for i in 1 2 3 4 5 6 7 8 9 10; do ldapsearch -Q -Y EXTERNAL -H ldapi:/// -b cn=config -s base >/dev/null 2>&1 && break; sleep 0.5; done
ldapmodify -Q -Y EXTERNAL -H ldapi:/// -f /setup/config.ldif
ldapadd -x -D cn=admin,dc=example,dc=org -w admin-secret -H ldapi:/// -f /setup/data.ldif
kill "$PID"; wait "$PID" || true
sleep 1
