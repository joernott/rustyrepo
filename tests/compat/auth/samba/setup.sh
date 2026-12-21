#!/bin/sh
set -eu
mv /etc/samba/smb.conf /etc/samba/smb.conf.orig 2>/dev/null || true
samba-tool domain provision --realm=EXAMPLE.TEST --domain=EXAMPLE --server-role=dc \
    --dns-backend=SAMBA_INTERNAL --adminpass='Admin-Passw0rd!' --use-rfc2307 --host-name=dc1

# TLS with a test CA; the server certificate is valid for localhost.
mkdir -p /certs && cd /certs
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Rustyrepo Test CA" \
    -keyout ca.key -out ca.pem -addext "basicConstraints=critical,CA:true" -addext "keyUsage=keyCertSign"
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout server.key -out server.csr
printf 'subjectAltName=DNS:localhost,DNS:dc1.example.test,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n' > ext
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 -extfile ext -out server.pem
chmod 0600 server.key
sed -i '/^\[global\]/a \ \ \ \ \ \ \ \ tls enabled = yes\n        tls keyfile = /certs/server.key\n        tls certfile = /certs/server.pem\n        tls cafile = /certs/ca.pem' /etc/samba/smb.conf

# Users: svc-rr (service account), dave (nested admin via it-staff),
# erin (operator), frank (admin, disabled), grace (no group).
samba-tool user setexpiry Administrator --noexpiry
for u in svc-rr dave erin frank grace; do
    samba-tool user create "$u" "Passw0rd-$u!" --use-username-as-cn
done
samba-tool group add rr-admins
samba-tool group add rr-operators
samba-tool group add it-staff
samba-tool group addmembers it-staff dave
samba-tool group addmembers rr-admins it-staff,frank
samba-tool group addmembers rr-operators erin
samba-tool user disable frank
