#!/bin/sh
# Standalone Samba, SMB 3.1.1 only, share "qual" at /srv/qual for the
# disposable user smbqual (server uid 1500). No POSIX extensions, no special
# caching or oplock settings: ordinary defaults.
set -eu
: "${SMB_PASSWORD:?SMB_PASSWORD is required}"
useradd -M -u 1500 -s /usr/sbin/nologin smbqual
printf '%s\n%s\n' "$SMB_PASSWORD" "$SMB_PASSWORD" | smbpasswd -a -s smbqual >/dev/null
mkdir -p /srv/qual
chown 1500:1500 /srv/qual
cat > /etc/samba/smb.conf <<'EOF'
[global]
server role = standalone server
server min protocol = SMB3_11
disable netbios = yes
smb ports = 445
load printers = no
printing = bsd
printcap name = /dev/null
disable spoolss = yes
log level = 1
[qual]
path = /srv/qual
read only = no
valid users = smbqual
EOF
exec smbd --foreground --no-process-group --debug-stdout
