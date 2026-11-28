# Storage

See [procedure](../../.agents/rules/storage.md#reporting-procedure).

Official server installs: [retention rule and steps](../../.agents/rules/storage.md#server-installs),
`tools/install_retention.py`.

## Daily storage ledger

`tools/storage_ledger.py` (F-1295) measures the host once a day and appends one
JSON line to `${XDG_STATE_HOME:-~/.local/state}/icarus-storage/ledger.jsonl`
(owner-only, last 400 lines kept). It reports and deletes nothing.

```bash
python3 tools/storage_ledger.py record   # measure, append, print the status line
python3 tools/storage_ledger.py status   # the latest status line and its age; always exits 0
```

`python3 -m tools.memory status` and `bash tools/storage_report.sh` print the
latest status line. Each entry holds the UTC time; `df` size, used and available
bytes of the filesystem holding the primary checkout; allocated bytes of
disjoint roots; breakdown fields (each `work/*/official`, each worktree's
`target`, the cliproxyapi `logs` directory), which are recorded and never
ranked; unregistered checkouts; the status and its message. The module
docstring lists the roots.

| Status | Exit | Meaning |
| --- | --- | --- |
| `ok` | 0 | At least 55 GiB free, no warning below |
| `warning` | 10 | 45 to 55 GiB free; or used space more than 20 GiB above the newest entry at least seven days old; or an unregistered checkout |
| `alert` | 20 | Less than 45 GiB free |
| `incomplete` | 30 | The system-root file is missing, malformed, lacks a root or is older than 36 hours; a root has unreadable entries; or the checkout cannot be measured |

The most severe status wins. The message names the free space, the three roots
that grew most against the seven-day-old entry, and each unregistered checkout.
A root that does not exist is recorded as `absent`.

### System roots

`/opt/docker-all`, `/var/lib/containerd` and `/var/log` are not readable by the
user, and the ledger never calls `sudo`. A root timer writes their allocated
bytes to `/var/lib/icarus-storage/system-roots.tsv` (lines `bytes<TAB>path`)
with a fixed `du -sx -B1` per path, through a temporary file renamed into
place. No repository code runs as root. Each path gets its own `du`: one `du`
given nested paths counts shared inodes once across its arguments and omits or
reduces the nested one. A failed run leaves the previous file; after 36 hours
the ledger reports `incomplete`.

### Install

The units are host configuration, not committed files. Run these from any
checkout of the repository; nothing is installed by the repository's tools.

User units (the ledger; the same pattern as `icarus-memory-backup.timer`):

```bash
primary=$(dirname -- "$(git rev-parse --path-format=absolute --git-common-dir)")
mkdir -p ~/.config/systemd/user
cat > ~/.config/systemd/user/icarus-storage-ledger.service <<EOF
[Unit]
Description=icarus daily storage ledger

[Service]
Type=oneshot
WorkingDirectory=$primary
Environment=PATH=/usr/bin:/bin
ExecStart=/usr/bin/python3 -B tools/storage_ledger.py record
# 10 is a warning: logged, not a failed unit. 20 (alert) and 30 (incomplete) fail the unit.
SuccessExitStatus=10
Nice=10
IOSchedulingClass=idle
EOF
cat > ~/.config/systemd/user/icarus-storage-ledger.timer <<'EOF'
[Unit]
Description=icarus daily storage ledger

[Timer]
OnCalendar=daily
RandomizedDelaySec=900
Persistent=true

[Install]
WantedBy=timers.target
EOF
systemctl --user daemon-reload
systemctl --user enable --now icarus-storage-ledger.timer
```

System units (root; they write the system-root file and nothing else):

```bash
sudo tee /etc/systemd/system/icarus-storage-system-roots.service >/dev/null <<'EOF'
[Unit]
Description=icarus storage: allocated bytes of the system roots for the storage ledger

[Service]
Type=oneshot
StateDirectory=icarus-storage
StateDirectoryMode=0755
UMask=0022
WorkingDirectory=/var/lib/icarus-storage
ExecStart=/bin/sh -c 'set -e; for p in /opt/docker-all /var/lib/containerd /var/log /opt/docker-all/miscSoftware/cliproxyapi/logs; do [ ! -e "$p" ] || du -sx -B1 -- "$p"; done > .system-roots.tsv.tmp; mv -f -- .system-roots.tsv.tmp system-roots.tsv'
ProtectSystem=strict
ProtectHome=yes
PrivateNetwork=yes
NoNewPrivileges=yes
Nice=10
IOSchedulingClass=idle
EOF
sudo tee /etc/systemd/system/icarus-storage-system-roots.timer >/dev/null <<'EOF'
[Unit]
Description=icarus storage: system roots for the storage ledger

[Timer]
# Before the user ledger's midnight run; the ledger accepts a file up to 36 hours old.
OnCalendar=*-*-* 23:30:00
RandomizedDelaySec=600
Persistent=true

[Install]
WantedBy=timers.target
EOF
sudo systemctl daemon-reload
sudo systemctl enable --now icarus-storage-system-roots.timer
```

First run and check:

```bash
sudo systemctl start icarus-storage-system-roots.service
cat /var/lib/icarus-storage/system-roots.tsv        # four lines, bytes<TAB>path
systemctl --user start icarus-storage-ledger.service
python3 tools/storage_ledger.py status
systemctl --user list-timers icarus-storage-ledger.timer
systemctl list-timers icarus-storage-system-roots.timer
```

`systemctl --user start` reports a failure for an `alert` or `incomplete` run;
the status line says why. Like the memory backup, the user timer runs only
while the user's systemd instance does (`loginctl show-user "$USER" -p Linger`).

### Uninstall

```bash
systemctl --user disable --now icarus-storage-ledger.timer
rm -- ~/.config/systemd/user/icarus-storage-ledger.service ~/.config/systemd/user/icarus-storage-ledger.timer
systemctl --user daemon-reload
sudo systemctl disable --now icarus-storage-system-roots.timer
sudo rm -- /etc/systemd/system/icarus-storage-system-roots.service /etc/systemd/system/icarus-storage-system-roots.timer
sudo systemctl daemon-reload
```

The ledger (`~/.local/state/icarus-storage/`) and `/var/lib/icarus-storage/`
stay; remove them only deliberately.
