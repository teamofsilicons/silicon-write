#!/usr/bin/env bash
# One copy of the backend, as it goes live: it may stop at any moment, and nothing that was saved is lost or done twice.
#   deploy/pods/restart.sh [IMAGE]
# IMAGE is the backend's image and CONVERTER_IMAGE the converter's; without them it builds them. Needs Docker and openssl.
source "$(dirname "$0")/lib.sh"

# The copy has two names, because the steps in checks.mjs and every-call.mjs ask two copies in turn.
begin() { copy backend copy-1 copy-2; }
end() { # TERM or KILL. The next copy starts with nothing kept: an empty /tmp and no memory.
  local begun=$SECONDS code
  docker kill -s "$1" "$(name backend)" >/dev/null
  code="$(docker wait "$(name backend)")"
  if [ "$1" = TERM ]; then
    [ "$code" = 0 ] || { echo "   NO  it ended with $code"; exit 1; }
    [ $((SECONDS - begun)) -le 30 ] || { echo "   NO  it took $((SECONDS - begun)) s to stop"; exit 1; }
  fi
  check_log backend
  stop_now backend
}

prepare
echo "== The first start"
begin
ask checks.mjs not-ready copy-1          # healthy, but the database has no tables yet
address="postgres://postgres:test@postgres:5432/write?sslmode=verify-full"
if program migrate >/dev/null 2>&1; then echo "   NO  it trusted a database that nobody vouches for"; exit 1; fi
address=""
program migrate
before="$(sql "select string_agg(version || ' ' || installed_on, ',' order by version) from _sqlx_migrations")"
program migrate
[ "$(sql "select string_agg(version || ' ' || installed_on, ',' order by version) from _sqlx_migrations")" = "$before" ] || { echo "   NO  the second migrate changed something"; exit 1; }
echo "   ok  a second migrate changes nothing"
ask checks.mjs ready copy-1
docker logs "$(name converter)" 2>&1 | grep -c "the box around the converters works" >/dev/null || { echo "   NO  the converter's box doesn't work here"; docker logs "$(name converter)"; exit 1; }
echo "   ok  the converter's box works"
[ "$(sql "select count(*) > 0 and bool_and(ssl) from pg_stat_ssl join pg_stat_activity using (pid) where client_addr is not null")" = t ] || { echo "   NO  a connection to the database isn't encrypted"; exit 1; }
echo "   ok  $(sql "select split_part(version(), ' on ', 1)"), only encrypted, and only with the right certificate"
[ "$(sql "select count(*) <= 5 from pg_stat_activity where client_addr is not null")" = t ] || { echo "   NO  more than 5 connections"; exit 1; }
echo "   memory without work: $(docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' "$(name backend)" "$(name converter)" | sed "s/silicon-write-//; s/-$run//; s/ \/.*//" | tr '\n' ',' | sed 's/,$//')"
echo "   image size: backend $(docker image inspect -f '{{.Size}}' "$SERVER_IMAGE" | awk '{printf "%.0f MB", $1/1e6}'), converter $(docker image inspect -f '{{.Size}}' "$CONVERTER_IMAGE" | awk '{printf "%.0f MB", $1/1e6}')"

echo "== In production, with exactly the settings deploy/pod.yaml says it needs"
# In a network of its own without a way out, so that no real address can be reached.
closed="$net-closed"
docker network create --internal "$closed" >/dev/null
docker network connect --alias postgres "$closed" "$(name postgres)"
docker network connect "$closed" "$(name node)"
list() { sed -n "s/^$1: \[\([^]]*\)\].*/\1/p" deploy/pod.yaml | tr ',' '\n' | tr -d ' '; }
settings_of_the_pod() { awk '/^env:/ {inside=1; next} /^[^ #]/ {inside=0} inside && /^  [A-Z]/ {sub(/:.*/, ""); print $1}' deploy/pod.yaml; list secrets; }
in_production=(-v "$folder/tls/rds.pem:/certificates/rds.pem:ro")
for one in $(settings_of_the_pod | grep -vxF "$(list optional)"); do
  case "$one" in
    WRITE_ENVIRONMENT) value=production ;;
    WRITE_DATABASE_URL) value="$(database_url write)" ;;
    WRITE_FILES_BUCKET) value=write-files ;;
    WRITE_CONVERTER_URL) value=http://write-converter:8080 ;;
    WRITE_TICKET_SECRET) value=made-up-for-the-test-0123456789abcdef ;;
    WRITE_*) value=made-up-for-the-test ;;
    SILICON_*) value=https://somebody.example.test ;;
    *) echo "   NO  restart.sh has no value for $one"; exit 1 ;;
  esac
  in_production+=(-e "$one=$value")
done
production() { docker run -d --name "$(name production)" --network "$closed" --network-alias production "${as_pod[@]}" --tmpfs /tmp:size=16m "${in_production[@]}" "$@" "$SERVER_IMAGE" serve >/dev/null; }
started+=("$(name production)")
production
ask checks.mjs ready production
docker kill -s TERM "$(name production)" >/dev/null
[ "$(docker wait "$(name production)")" = 0 ]
check_log production
stop_now production
echo "   ok  it gets ready with $((${#in_production[@]} / 2 - 1)) settings, and stops"
production -e SILICON_ACCOUNTS_BACKEND_URL=http://backend.accounts.example.test
for _ in $(seq 1 20); do [ "$(docker inspect -f '{{.State.Running}}' "$(name production)")" = true ] || break; sleep 0.5; done
[ "$(docker inspect -f '{{.State.Running}} {{.State.ExitCode}}' "$(name production)")" != "false 0" ] && docker logs "$(name production)" 2>&1 | grep "SILICON_ACCOUNTS_BACKEND_URL" | grep -c https >/dev/null \
  && [ "$(docker inspect -f '{{.State.Running}}' "$(name production)")" = false ] || { echo "   NO  it accepted a plain http address for Accounts"; exit 1; }
stop_now production
echo "   ok  it refuses to start with a plain http address for Accounts"

echo "== What people save"
ask checks.mjs share
ask checks.mjs formats
docker exec "$(name node)" node /pods/checks.mjs retry &   # the converter dies while it is at work
sleep 1; docker kill "$(name converter)" >/dev/null; docker start "$(name converter)" >/dev/null
wait $!

echo "== Every API call: the normal case, without a sign-in, with somebody else's, and with wrong input"
ask every-call.mjs

for how in TERM KILL; do
  echo "== Stopped in the middle of work with SIG$how, and a new copy with nothing kept"
  docker exec "$(name node)" node /pods/checks.mjs work 30 &
  work=$!
  sleep 8; end "$how"; sleep 1; begin
  wait $work
  ask checks.mjs still-there
done

echo "== Tings and emails: none lost, none twice"
ask checks.mjs slow 400
queue 30 stopped
sleep 2; end TERM; begin; ask checks.mjs ready copy-1
ask checks.mjs sent stopped 30 exactly   # what was being sent was finished and written down
queue 30 killed
sleep 2; end KILL; begin; ask checks.mjs ready copy-1
ask checks.mjs sent killed 30 one-more   # only what was being sent when it was killed may come again
ask checks.mjs slow 0

echo "== migrate on a copy of an old database"
# The database as it is now, taken back to before this version's migration 0012.
database=old
in_postgres() { docker exec -i "$(name postgres)" sh -c "$1"; }
in_postgres 'createdb -U postgres old && pg_dump -U postgres write | psql -q -U postgres -v ON_ERROR_STOP=1 old >/dev/null && createdb -U postgres first'
sql "alter table email_outbox drop column next_at; drop table files_to_delete, leases; delete from _sqlx_migrations where version >= 12"
for one in migrations/00{01,02,03,04,05,06,07,08,09,10,11}_*.sql; do in_postgres 'psql -q -1 -U postgres -v ON_ERROR_STOP=1 first >/dev/null' < "$one"; done
shape() { in_postgres "pg_dump -s -U postgres -T _sqlx_migrations $1" | grep -vE '^\\(un)?restrict '; }
[ "$(shape old)" = "$(shape first)" ] || { diff <(shape old) <(shape first); echo "   NO  that isn't the old database's shape"; exit 1; }
queue 5 old
# Every table's rows, in the columns it has now.
questions="$(sql "select format('select %L, count(*), md5(coalesce(string_agg(md5(t::text), '''' order by md5(t::text)), '''')) from (select %s from %I) t;', table_name, string_agg(quote_ident(column_name), ',' order by ordinal_position), table_name)
  from information_schema.columns where table_schema = 'public' and table_name <> '_sqlx_migrations' group by table_name order by table_name")"
before="$(sql "$questions")"
address="$(database_url old)"
program migrate; program migrate
[ "$(sql "$questions")" = "$before" ] || { diff <(echo "$before") <(sql "$questions"); echo "   NO  migrate changed old rows"; exit 1; }
echo "   ok  migrate, twice: all $(echo "$before" | wc -l | tr -d ' ') tables keep their $(echo "$before" | awk -F'|' '{n += $2} END {print n}') rows as they were"
end TERM; begin
ask checks.mjs ready copy-1
ask checks.mjs still-there
ask checks.mjs sent old 5 exactly
end TERM
echo "   ok  its log is only JSON lines, and has no token"
echo; echo "Passed: one copy, restarts, every API call, migrate"
