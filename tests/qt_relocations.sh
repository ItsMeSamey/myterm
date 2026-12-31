#!/bin/sh
# Qt builds requiring indirect external access reject executable copies
# of exported Qt data at load time, before main or even --version runs.
set -eu
LC_ALL=C readelf -rW "${1:?provide MyTerm ELF}" | awk '
    /Relocation section/ { seen=1 }
    /_COPY[[:space:]]/ && /@Qt_/ {
        print "Incompatible Qt copy relocation:", $0 > "/dev/stderr"
        bad=1
    }
    END { exit (!seen || bad) }
'
