#!/bin/sh
# Log checker for the paper build.
#
# FAILS on:  any overfull hbox (the threshold of 1pt named in the build notes
#            is subsumed: we allow none at all), any underfull hbox, any
#            undefined reference or citation, any missing character, any
#            float too large for the page.
# REPORTS:   overfull and underfull vboxes, which page layout can force.
#
# NOTE ON grep: on this host `grep` is a ugrep wrapper that treats a LaTeX
# .log as binary and silently prints nothing.  Every grep below is therefore
# `command grep -a`.  Do not "simplify" it back.
#
# Usage: ./check.sh main.log

set -eu

LOG="${1:-main.log}"

if [ ! -f "$LOG" ]; then
    echo "check: $LOG not found; run make first" >&2
    exit 2
fi

status=0

report() {
    # report LABEL PATTERN FATAL
    label="$1"; pattern="$2"; fatal="$3"
    hits=$(command grep -a -E "$pattern" "$LOG" || true)
    if [ -z "$hits" ]; then
        printf '%-28s none\n' "$label"
    else
        n=$(printf '%s\n' "$hits" | command grep -a -c '' )
        if [ "$fatal" = fatal ]; then
            printf '%-28s %s FAIL\n' "$label" "$n"
            status=1
        else
            printf '%-28s %s (informational)\n' "$label" "$n"
        fi
        printf '%s\n' "$hits" | sed 's/^/    /'
    fi
}

echo "== $LOG =="
report "overfull hbox"        'Overfull \\hbox'                       fatal
report "underfull hbox"       'Underfull \\hbox'                      fatal
report "missing character"    'Missing character'                     fatal
report "undefined reference"  'Warning: (Reference|Citation).*undefined|There were undefined references|There were undefined citations' fatal
report "multiply defined"     'Warning: (Label|Citation).*multiply defined' fatal
# A float taller than the page drifts to the end of the document with every
# later float behind it; the log says so only in this warning.
report "float too large"      'Float too large'                       fatal
report "overfull vbox"        'Overfull \\vbox'                       info
report "underfull vbox"       'Underfull \\vbox'                      info

if [ "$status" -eq 0 ]; then
    echo "CHECK PASSED"
else
    echo "CHECK FAILED"
fi
exit "$status"
