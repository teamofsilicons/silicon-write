#!/usr/bin/env bash
# All tests of the backend against finished images. The deploy workflow calls it before anything goes live:
#   [CONVERTER_IMAGE=…] deploy/pods/test.sh IMAGE
# IMAGE is the backend's image, exactly the one that will go live. Without CONVERTER_IMAGE the converter's image is built
# here. Needs Docker, openssl and Node. It ends with 0 only if every part passed and really tested something.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
[ $# = 1 ] || { echo "usage: deploy/pods/test.sh IMAGE"; exit 2; }
if [ -z "${CONVERTER_IMAGE:-}" ]; then
  export CONVERTER_IMAGE=silicon-write-converter:test
  docker build -q -t "$CONVERTER_IMAGE" -f deploy/converter/Dockerfile . >/dev/null || exit 1
fi

said="$(mktemp)"
trap 'rm -f "$said"' EXIT
verdicts=()
failed=0
part() { # what it is, the script, the fewest checks it must report as "   ok  "
  local checks begun=$SECONDS command=("$2")
  echo; echo "######## $1"
  if [ ! -f "$2" ]; then
    verdicts+=("NO  $1: not done yet, $2 is missing"); failed=1; return
  fi
  [[ "$2" != *.mjs ]] || command=(node "$2")
  if ! "${command[@]}" "$IMAGE" 2>&1 | tee "$said"; then
    verdicts+=("NO  $1: failed after $((SECONDS - begun)) s"); failed=1; return
  fi
  checks="$(grep -c '^   ok  ' "$said")"
  if [ "$checks" -lt "$3" ]; then
    verdicts+=("NO  $1: only $checks checks, expected $3 or more"); failed=1; return
  fi
  verdicts+=("ok  $1: $checks checks in $((SECONDS - begun)) s")
}
IMAGE="$1"
# On GitHub the box has its own step before this one, which says here how it ended (.github/workflows/pod.yml).
if [ "${BOX_TESTS:-success}" != success ]; then
  verdicts+=("NO  The box around the converters: its tests failed, see that step"); failed=1
fi
part "One copy: restarts, every API call, messages, migrate" deploy/pods/restart.sh 30
part "Live writing through a restart" deploy/pods/live-restart.mjs 31
part "Edits that end while they are saved" deploy/pods/unfinished-edits.mjs 12
part "check-docs" deploy/pods/check-docs.mjs 10
part "Moving the old server's files" deploy/pods/move-data-test.sh 10

echo; echo "######## Result"
printf '%s\n' "${verdicts[@]}"
exit "$failed"
