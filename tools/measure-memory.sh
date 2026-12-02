#!/usr/bin/env bash
# Sample a running Satori's memory, CPU and threads every few seconds,
# for the baselines in #106 and #110. Run Satori first (the Flatpak, a
# release build), then:
#
#   tools/measure-memory.sh [interval-seconds] [output.csv]
#
# Stop with Ctrl+C. It prints the peaks and keeps the CSV.
#
# Columns, in MiB except where noted:
#   rss      resident memory, what most tools show
#   pss      RSS with shared pages split between processes
#   anon     private memory the app allocated (heap, stacks)
#   lmdb     resident pages of the LMDB store's mapping. They count in
#            RSS, but the system can usually take clean ones back
#   cpu_s    total CPU time so far, in seconds
#   threads  thread count
#   fds      open files and sockets
#
# Nothing private is recorded: only numbers from /proc, no paths, posts,
# keys or relay addresses.
set -euo pipefail

INTERVAL="${1:-5}"
OUT="${2:-satori-memory-$(date +%Y%m%d-%H%M%S).csv}"

pid=$(pgrep -xn satori-desktop || true)
if [[ -z $pid ]]; then
    echo "satori-desktop isn't running; start it first" >&2
    exit 1
fi
ticks=$(getconf CLK_TCK)

echo "time,rss,pss,anon,lmdb,cpu_s,threads,fds" > "$OUT"
peak_rss=0 peak_anon=0 peak_pss=0

summary() {
    echo
    echo "peaks (MiB): rss $peak_rss, pss $peak_pss, anon $peak_anon"
    echo "samples in $OUT"
}
trap 'summary; exit 0' INT TERM

echo "sampling pid $pid every ${INTERVAL}s into $OUT (Ctrl+C to stop)"
while kill -0 "$pid" 2>/dev/null; do
    # smaps_rollup: whole-process totals in kB.
    read -r rss pss anon < <(awk '
        /^Rss:/ { r = $2 } /^Pss:/ { p = $2 }
        /^Anonymous:/ { an = $2 }
        END { print int(r / 1024), int(p / 1024), int(an / 1024) }
    ' "/proc/$pid/smaps_rollup")
    # The LMDB store: resident kB of every mapping of a .mdb file.
    lmdb=$(awk '
        /^[0-9a-f]+-[0-9a-f]+ / { m = ($NF ~ /\.mdb$/) }
        m && /^Rss:/ { s += $2 }
        END { print int(s / 1024) }
    ' "/proc/$pid/smaps")
    # utime + stime are fields 14 and 15 of stat (after the comm field).
    cpu=$(awk -v t="$ticks" '{ sub(/.*\) /, ""); printf "%.1f", ($12 + $13) / t }' "/proc/$pid/stat")
    threads=$(awk '/^Threads:/ { print $2 }' "/proc/$pid/status")
    fds=$(find "/proc/$pid/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)
    echo "$(date +%H:%M:%S),$rss,$pss,$anon,$lmdb,$cpu,$threads,$fds" >> "$OUT"
    (( rss > peak_rss )) && peak_rss=$rss
    (( pss > peak_pss )) && peak_pss=$pss
    (( anon > peak_anon )) && peak_anon=$anon
    printf '\r%s  rss %5s  anon %5s  lmdb %5s  cpu %7ss  threads %3s ' \
        "$(date +%H:%M:%S)" "$rss" "$anon" "$lmdb" "$cpu" "$threads"
    sleep "$INTERVAL"
done
echo
echo "satori-desktop exited"
summary
