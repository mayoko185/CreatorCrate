# Disposable representative SMB server for smb-qualify.sh: Debian bookworm's
# Samba (4.17, the recorded reference environment), one share, one disposable
# user. Configuration is written at start from SMB_PASSWORD.
FROM node:24.19.0-bookworm-slim
RUN apt-get update \
  && apt-get install -y --no-install-recommends samba \
  && rm -rf /var/lib/apt/lists/*
COPY samba-entrypoint.sh /usr/local/bin/samba-entrypoint.sh
RUN chmod 0755 /usr/local/bin/samba-entrypoint.sh
ENTRYPOINT ["/usr/local/bin/samba-entrypoint.sh"]
