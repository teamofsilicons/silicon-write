#!/usr/bin/env bash
# The two copies test: two copies of the backend side by side. Write goes live with one copy, so nothing waits for this
# test; restart.sh is the one that counts. What two copies still can't do is live writing (README.md).
# Needs Docker and openssl. Start it from anywhere:
#   deploy/pods/two-copies.sh [IMAGE]
# IMAGE is the backend's image and CONVERTER_IMAGE the converter's; without them it builds them.
source "$(dirname "$0")/lib.sh"

prepare
converter_works() { docker logs "$(name converter)" 2>&1 | grep -c "the box around the converters works" >/dev/null; }

echo "== Before the first start"
copy copy-1
ask checks.mjs not-ready copy-1          # healthy, but the database has no tables yet
address="postgres://postgres:test@postgres:5432/write?sslmode=verify-full"
if program migrate >/dev/null 2>&1; then echo "   NO  it trusted a database that nobody vouches for"; exit 1; fi
address=""
program migrate
program migrate                          # again: changes nothing
copy copy-2
ask checks.mjs ready copy-1 copy-2
if converter_works; then echo "   ok  the converter's box works"; else echo "   NO  the converter's box doesn't work here"; docker logs "$(name converter)"; exit 1; fi
[ "$(sql "select count(*) > 0 and bool_and(ssl) from pg_stat_ssl join pg_stat_activity using (pid) where client_addr is not null")" = t ] || { echo "   NO  a connection to the database isn't encrypted"; exit 1; }
echo "   ok  $(sql "select split_part(version(), ' on ', 1)"), only encrypted, and only with the right certificate"
echo "   memory without work: $(docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' "$(name copy-1)" "$(name copy-2)" "$(name converter)" | sed "s/silicon-write-//; s/-$run//; s/ \/.*//" | tr '\n' ',' | sed 's/,$//')"
echo "   image size: backend $(docker image inspect -f '{{.Size}}' "$SERVER_IMAGE" | awk '{printf "%.0f MB", $1/1e6}'), converter $(docker image inspect -f '{{.Size}}' "$CONVERTER_IMAGE" | awk '{printf "%.0f MB", $1/1e6}')"

echo "== 1. What one copy saves, the other can read at once"
ask checks.mjs share

echo "== Files from people, opened and downloaded through the converter"
ask checks.mjs formats
docker exec "$(name node)" node /pods/checks.mjs retry &   # the converter dies while it is at work
sleep 1; docker kill "$(name converter)" >/dev/null; docker start "$(name converter)" >/dev/null
wait $!

echo "== 2. A message for a live connection on copy 1 also arrives when copy 2 sends it"
if [ -x deploy/pods/live.sh ]; then
  NET="$net" COPY_1="$(name copy-1)" COPY_2="$(name copy-2)" NODE="$(name node)" deploy/pods/live.sh
  live="passed"
else
  echo "   not done yet"
  live="not done yet"
fi

echo "== 3. Timed work happens once"
ask checks.mjs slow 30
queue 60 both
ask checks.mjs sent both 60 exactly
ask checks.mjs slow 400
queue 30 stopped
sleep 2; docker kill -s TERM "$(name copy-1)" >/dev/null
ask checks.mjs sent stopped 30 exactly   # what copy 1 was sending was finished and written down
code="$(docker wait "$(name copy-1)")"; [ "$code" = 0 ] || { echo "copy 1 ended with $code"; exit 1; }
stop_now copy-1; copy copy-1; ask checks.mjs ready copy-1
queue 30 killed
sleep 2; docker kill "$(name copy-1)" >/dev/null
ask checks.mjs sent killed 30 one-more   # its one ting and one email come again when their lease ends
ask checks.mjs slow 0
stop_now copy-1; copy copy-1; ask checks.mjs ready copy-1

echo "== 4. Copy 1 is stopped in the middle of requests: none fails"
docker exec "$(name node)" node /pods/checks.mjs load &
load=$!
sleep 5; begun=$SECONDS
docker kill -s TERM "$(name copy-1)" >/dev/null
code="$(docker wait "$(name copy-1)")"
wait $load
[ "$code" = 0 ] || { echo "copy 1 ended with $code"; exit 1; }
echo "   ok  copy 1 ended by itself after $((SECONDS - begun)) s"

echo "== 5. Both start again with nothing kept, and everything is still there"
stop_now copy-1; stop_now copy-2; stop_now converter
converter; copy copy-1; copy copy-2
ask checks.mjs ready copy-1 copy-2
ask checks.mjs still-there

echo "== What must not be in the logs"
check_log copy-1; check_log copy-2
echo "   ok  only JSON lines, and no token"

echo
echo "Passed: 1, 3, 4, 5. Point 2 (live connections): $live."
