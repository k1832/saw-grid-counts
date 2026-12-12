#!/usr/bin/env bash
# Desktop-side watch of the two Hetzner record boxes: every 2 h append one line
# per box (pass, phase, minutes, latest attestation line) to artifacts/hetzner-watch.log,
# only when something changed. Run detached:
#   systemd-run --user --unit saw-hetzner-watch --collect -p WorkingDirectory=$PWD bash deploy/hetzner_watch.sh
LOG=artifacts/hetzner-watch.log; prev=""
while true; do
  out=""
  for b in saw-hetzner:a27:hetzner1 saw-hetzner2:ham28:hetzner2; do
    h=${b%%:*}; r=${b#*:}; p=${r%%:*}; n=${r#*:}
    line=$(timeout 60 ssh -o ConnectTimeout=15 -o BatchMode=yes $h "grep -h '^=== pass' /home/k1832/campaign.log | tail -1 | grep -o 'pass [0-9]*'; grep -h '^phase' /mnt/scratch/$p-p*/run.log 2>/dev/null | tail -1 | awk '{print \$2, int(\$11/60)\"min\"}'; grep -aE 'attested|ATTESTATION FAILED|CONSISTENT|CAVEAT|Campaign complete|Range complete' /home/k1832/campaign.log | tail -1" 2>/dev/null | tr '\n' ' ')
    out="$out$n: ${line:-ssh-failed} | "
  done
  [ "$out" != "$prev" ] && { echo "$(date -u +%FT%TZ) $out" >> "$LOG"; prev="$out"; }
  sleep 7200
done
