#!/usr/bin/env sh
# Non-blocking Claude Code Stop hook for Alejandria.
# Checks loopback availability and prints a short reminder without blocking session exit.

BASE_URL="${ALEJANDRIA_URL:-http://127.0.0.1:8090}"
BASE_URL="${BASE_URL%/}"

if command -v curl >/dev/null 2>&1; then
  if curl -fsS --max-time 2 -I "$BASE_URL/" >/dev/null 2>&1; then
    printf '[Alejandria] Server reachable at %s. If you completed work, remember to call registrar_acta.\n' "$BASE_URL"
  else
    printf '[Alejandria] Server not reachable at %s (watcher will still import transcripts when started).\n' "$BASE_URL"
  fi
fi

exit 0
