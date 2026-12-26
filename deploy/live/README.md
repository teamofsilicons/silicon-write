# Where Write runs now

Write's API moved on 2026-12-25 from its own EC2 instance in `us-east-2` to a server in `us-east-1` that it shares
with other apps (Ubuntu 24.04, ARM64). The old instance was terminated the same day. The files here are Write's own
part of the shared server's setup, copied on 2026-12-26. The server-wide options and the other apps' setup are left
out. `Caddyfile.write` has changed since: the address is `backend.write.teamofsilicons.com`, no longer `api.write`. The
server and DNS need the same change before anything that calls the new address goes live.

| file | on the server | what it does |
| --- | --- | --- |
| [Caddyfile.write](Caddyfile.write) | Write's site in `/etc/caddy/Caddyfile` | sends `backend.write.teamofsilicons.com` to the API on local port 4371 |
| [90-shared-host.conf](90-shared-host.conf) | `/etc/systemd/system/silicon-write.service.d/` | keeps the API away from the server's AWS credentials, and starts it under the AppArmor profile below |
| [apparmor-silicon-write](apparmor-silicon-write) | `/etc/apparmor.d/silicon-write` | lets the document converters use Bubblewrap, which Ubuntu 24.04 blocks by default |

The rest is what [install.py](../install.py) writes, byte for byte: `silicon-write.service`,
`silicon-write-backup.service` and `silicon-write-backup.timer`. The release is still in
`/opt/silicon-write/releases/<revision>`, the settings in `/etc/silicon-write/api.env` and the uploaded files in
`/var/lib/silicon-write/data`. The database `silicon_write` is in the server's shared PostgreSQL 16.

**Do not run `install.py` on the shared server.** It was written for a server that only runs Write: it installs and
starts a second Caddy, on the ports the shared one already uses.

**Do not delete the AWS stack `silicon-write-production`** (`us-east-2`). Its instance is gone, but it still holds the
bucket that receives the hourly backups, and that bucket's policy.
