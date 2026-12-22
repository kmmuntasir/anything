#!/bin/sh
# Samples the UI (main) thread's state + kernel wait channel every ~20ms.
# Temporary diagnostic for the typing-freeze work (see README); remove with that section.
# Usage: sample-ui-thread.sh <seconds>   — waits for the app (target/release/anything or /usr/bin/anything) to start.
END=$(( $(date +%s) + ${1:-900} ))
while [ "$(date +%s)" -lt "$END" ]; do
  P=$(pgrep -n -f '(release|bin)/anything$')
  [ -n "$P" ] || { sleep 0.5; continue; }
  st=$(cut -d' ' -f3 /proc/$P/task/$P/stat 2>/dev/null); w=$(cat /proc/$P/task/$P/wchan 2>/dev/null)
  echo "$(date +%T.%3N) $P $st $w"
  sleep 0.02
done
