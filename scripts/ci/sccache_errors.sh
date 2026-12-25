#!/usr/bin/env bash
# Prints why sccache cache reads or writes failed, from SCCACHE_ERROR_LOG
# (ci.yml): the most common messages, numbers masked. Always exits 0.
log="${SCCACHE_ERROR_LOG:-}"
[[ -f "$log" ]] || { echo "sccache_errors: no log"; exit 0; }
grep -E 'Error executing cache write|Cache read error| (ERROR|WARN) ' "$log" |
  sed -E 's/^\[[^]]*\] *//; s/\[[^]]*\]: //; s/[0-9]+/N/g' |
  cut -c1-300 | sort | uniq -c | sort -rn | head -20
exit 0
