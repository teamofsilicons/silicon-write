#!/usr/bin/env bash
# Tests the box around the converters (crates/confine) in Docker, with Docker's own settings and then as a
# pod runs: a normal user, a read-only disk and no rights at all. Run it from the repository's folder.
set -euo pipefail
image=silicon-write-box-tests
name="silicon-write-box-$$"
trap 'docker rm -f "$name" >/dev/null 2>&1 || true; docker rmi -f "$image" >/dev/null 2>&1 || true' EXIT
docker build -q -f deploy/converter/Dockerfile --target box-tests -t "$image" . >/dev/null
echo "Docker $(docker version --format '{{.Server.Version}} on {{.Server.Arch}}'), Linux $(docker run --rm --name "$name" --entrypoint uname "$image" -r)"
echo "--- as a pod runs"
docker run --rm --name "$name" --read-only --tmpfs /tmp:rw,nosuid,nodev,size=1g --cap-drop ALL --security-opt no-new-privileges "$image" --nocapture --test-threads=2 2>&1 | grep -vE '^$|=(yes|no)$|^running 1 test$|^names='
echo "--- with Docker's own settings only"
docker run --rm --name "$name" --tmpfs /tmp:size=1g "$image" --test-threads=2 2>&1 | grep -E '^test result|FAILED|panicked' 
