#!/usr/bin/env bash
# All tests of the backend against finished images. The deploy workflow calls it before anything goes live:
#   [CONVERTER_IMAGE=…] [ONLY=live-copies] deploy/pods/test.sh IMAGE
# IMAGE is the backend's image, exactly the one that will go live. Without CONVERTER_IMAGE the converter's image is built
# here. ONLY runs just the parts with this in their file's name. Needs Docker and openssl. It ends with 0 only if every part passed and really tested something.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
[ $# = 1 ] || { echo "usage: deploy/pods/test.sh IMAGE"; exit 2; }
if [ -z "${CONVERTER_IMAGE:-}" ]; then
  export CONVERTER_IMAGE=silicon-write-converter:test
  docker build -q -t "$CONVERTER_IMAGE" -f deploy/converter/Dockerfile . >/dev/null || exit 1
fi

# The live tests start containers themselves. They run in one with Node, so that no machine's own Node counts.
node_image=silicon-write-live-node:test
printf 'FROM %s\nRUN apk add --no-cache docker-cli\n' "${NODE_IMAGE:-node:22-alpine}" | docker build -q -t "$node_image" - >/dev/null || exit 1
in_node=(docker run --rm --init --network host -v /var/run/docker.sock:/var/run/docker.sock -v "$PWD:/write:ro" -e SEED -e AWAY_SECONDS -e KEEP_LOGS "$node_image" node --no-warnings)

said="$(mktemp)"
trap 'rm -f "$said"' EXIT
verdicts=()
failed=0
part() { # what it is, the script, the fewest checks it must report as "   ok  "
  [[ "$2" == *"${ONLY:-}"* ]] || return 0
  local checks begun=$SECONDS command=("$2")
  echo; echo "######## $1"
  if [ ! -f "$2" ]; then
    verdicts+=("NO  $1: not done yet, $2 is missing"); failed=1; return
  fi
  [[ "$2" != *.mjs ]] || command=("${in_node[@]}" "/write/$2")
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
part "Live writing with two copies" deploy/pods/live-copies.mjs 43
part "Two copies: everything else" deploy/pods/two-copies.sh 20
part "Edits that end while they are saved" deploy/pods/unfinished-edits.mjs 21
part "check-docs" deploy/pods/check-docs.mjs 13
part "Moving the old server's files" deploy/pods/move-data-test.sh 10

echo; echo "######## Result"
printf '%s\n' "${verdicts[@]}"
exit "$failed"
