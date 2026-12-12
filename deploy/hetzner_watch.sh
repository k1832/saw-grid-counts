#!/usr/bin/env bash
# Desktop-side watch of the two Hetzner record boxes: every 2 h append one line
# per box (pass, phase, minutes, latest attestation line) to
# artifacts/hetzner-watch.log, only when something changed.
# It ends on its own, so nothing keeps polling after the experiments: a box is
# finished once its driver has written crt-verdict.txt, and counts as gone
# after a day of failed checks (cancelled); the watch exits when no box is left
# running. Run detached (it does not survive a desktop reboot):
#   systemd-run --user --unit saw-hetzner-watch --collect -p WorkingDirectory=$PWD bash deploy/hetzner_watch.sh
LOG=artifacts/hetzner-watch.log
BOXES="saw-hetzner:a27:hetzner1 saw-hetzner2:ham28:hetzner2"
GIVE_UP=12   # consecutive failed checks, 2 h apart, before a box counts as gone
declare -A fails finished
prev=""
while true; do
  out=""; running=0
  for b in $BOXES; do
    h=${b%%:*}; r=${b#*:}; p=${r%%:*}; n=${r#*:}
    line=$(timeout 60 ssh -o ConnectTimeout=15 -o BatchMode=yes $h "grep -h '^=== pass' /home/k1832/campaign.log | tail -1 | grep -o 'pass [0-9]*'; grep -h '^phase' /mnt/scratch/$p-p*/run.log 2>/dev/null | tail -1 | awk '{print \$2, int(\$11/60)\"min\"}'; grep -aE 'attested|ATTESTATION FAILED|CONSISTENT|CAVEAT|Campaign complete|Range complete' /home/k1832/campaign.log | tail -1; test -f /home/k1832/$p-artifacts/crt-verdict.txt && echo FINISHED: \$(grep -E '^verdict|^digits|^expected' /home/k1832/$p-artifacts/crt-verdict.txt | tr -s ' ' | tr '\n' ' ')" 2>/dev/null | tr '\n' ' ')
    if [ -n "$line" ]; then fails[$n]=0; else fails[$n]=$(( ${fails[$n]:-0} + 1 )); fi
    case "$line" in *FINISHED:*) finished[$n]=1 ;; esac
    [ "${finished[$n]:-0}" = 1 ] || [ "${fails[$n]}" -ge "$GIVE_UP" ] || running=$((running + 1))
    out="$out$n: ${line:-ssh-failed} | "
  done
  [ "$out" != "$prev" ] && { echo "$(date -u +%FT%TZ) $out" >> "$LOG"; prev="$out"; }
  if [ "$running" -eq 0 ]; then
    echo "$(date -u +%FT%TZ) watch exiting: every box has finished or been unreachable for a day" >> "$LOG"
    exit 0
  fi
  sleep 7200
done
