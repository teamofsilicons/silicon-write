# The parts the tests in this folder share: a private Docker network with Postgres, a stand-in for S3, stand-ins
# for the other services, the converter, and copies of the backend that run like pods. `source` it.
#
# Everything is called silicon-write-<something>-$$ and is removed at the end, also after a failure. No port of the
# computer is used: requests come from a Node container in the same network (`ask`).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

run=$$
name() { echo "silicon-write-$1-$run"; }
net="$(name net)"
# What the containers read and write. Everything in it is made for this run.
folder="$PWD/.dev/pods-$run"
NODE_IMAGE="${NODE_IMAGE:-node:22-alpine}"
# As a pod: a normal user, a read-only disk and no rights at all.
as_pod=(--read-only --cap-drop ALL --security-opt no-new-privileges)
started=()

clean() {
  local code=$?
  if [ "$code" != 0 ]; then
    for one in "${started[@]+"${started[@]}"}"; do
      echo "--- the end of what $one said"
      docker logs --tail 25 "$one" 2>&1 | cut -c1-600 || true
    done
  fi
  # One pattern for the whole name: Docker joins several name filters with "or", which would hit other tests.
  docker ps -aq --filter "name=^/?silicon-write-[a-z0-9-]+-$run\$" | xargs -r docker rm -fv >/dev/null 2>&1 || true
  docker network rm "$net" "$net-closed" >/dev/null 2>&1 || true
  # Its files belong to the containers that made them.
  if [ -d "$folder" ]; then docker run --rm -v "$PWD/.dev:/made" "$NODE_IMAGE" rm -rf "/made/pods-$run" || true; fi
  exit "$code"
}
trap clean EXIT
trap 'exit 130' INT TERM

start() { # name, then the arguments of `docker run`
  local container; container="$(name "$1")"; shift
  docker run -d --name "$container" --network "$net" "$@" >/dev/null
  case " ${started[*]-} " in *" $container "*) ;; *) started+=("$container") ;; esac
}
stop_now() { docker rm -f "$(name "$1")" >/dev/null; }
sql() { docker exec "$(name "${server:-postgres}")" psql -U postgres -d "${database:-write}" -v ON_ERROR_STOP=1 -qtAc "$1"; }

# Runs one step of a test: `ask checks.mjs sharing`. What a step remembers for a later one is in /tmp of that container.
ask() { docker exec "$(name node)" node "/pods/$1" "${@:2}"; }

# Which database the backend uses. (Not in `settings`: a name given twice to Docker doesn't reliably count once.)
database_url() { echo "postgres://postgres:test@${2:-postgres}:5432/$1?sslmode=verify-full&sslrootcert=/certificates/rds.pem"; }
settings=(
  -e WRITE_ENVIRONMENT=development -e WRITE_LOG_FORMAT=json -e WRITE_KEEP_SERVING_SECONDS=5
  # As in production: only over TLS, and only to the server whose certificate that file vouches for.
  -v "$folder/tls/rds.pem:/certificates/rds.pem:ro"
  -e WRITE_APP_SECRET=made-up-for-the-test -e WRITE_TICKET_SECRET=made-up-for-the-test-0123456789abcdef
  -e WRITE_ACCOUNTS_WEBHOOK_SECRET=made-up-for-the-test
  -e SILICON_WRITE_URL=http://website.test -e SILICON_WRITE_BACKEND_URL=http://backend.test
  -e SILICON_ACCOUNTS_BACKEND_URL=http://stand-ins:8080 -e SILICON_TING_BACKEND_URL=http://stand-ins:8080
  -e SILICON_CONTACTS_BACKEND_URL=http://stand-ins:8080 -e SILICON_ORGANIZATIONS_BACKEND_URL=http://stand-ins:8080
  -e WRITE_POSTMARK_URL=http://stand-ins:8080/email -e WRITE_POSTMARK_TOKEN=made-up-for-the-test
  -e WRITE_DEEPGRAM_URL=http://stand-ins:8080/listen -e WRITE_DEEPGRAM_API_KEY=made-up-for-the-test
  -e WRITE_CONVERTER_URL=http://write-converter:8080
  -e WRITE_FILES_BUCKET=write-files -e WRITE_S3_ENDPOINT=http://s3:9090
  -e AWS_REGION=us-east-1 -e AWS_ACCESS_KEY_ID=made-up -e AWS_SECRET_ACCESS_KEY=made-up
)
extra=()   # more arguments of `docker run` for the backend
copy() { # its name, and more names it answers to
  local one names=()
  for one in "$@"; do names+=(--network-alias "$one"); done
  start "$1" "${names[@]}" "${as_pod[@]}" --tmpfs /tmp:size=16m --memory 1g "${settings[@]}" -e WRITE_DATABASE_URL="${address:-$(database_url write)}" "${extra[@]+"${extra[@]}"}" "$SERVER_IMAGE" serve
}
# What a copy wrote: only lines of JSON, and no token. Call it before the copy is removed.
check_log() {
  local wrong
  wrong="$(docker logs "$(name "$1")" 2>&1 | grep -cv '^{' || true)"
  [ "$wrong" = 0 ] || { echo "   NO  $1 wrote $wrong lines that aren't JSON"; exit 1; }
  wrong="$(docker logs "$(name "$1")" 2>&1 | grep -cE 'eyJ[A-Za-z0-9_-]+\.|sap_|ticket=|made-up-for-the-test' || true)"
  [ "$wrong" = 0 ] || { echo "   NO  $1 logged a token in $wrong lines"; exit 1; }
}
queue() { # how many tings and emails, and a word that makes their names new
  sql "insert into ting_outbox (type, for_uuid, key, data) select 'write.docShared', '$(ask checks.mjs who)', '$2-' || n, '{}' from generate_series(1, $1) n;
       insert into email_outbox (to_email, subject, text_body) select 'somebody@example.test', '$2-' || n, 'Hello' from generate_series(1, $1) n"
}
program() { docker run --rm --name "$(name "once-$RANDOM")" --network "$net" "${as_pod[@]}" --tmpfs /tmp:size=16m "${settings[@]}" -e WRITE_DATABASE_URL="${address:-$(database_url write)}" "${extra[@]+"${extra[@]}"}" "$SERVER_IMAGE" "$@"; }
converter() { start converter --network-alias write-converter "${as_pod[@]}" --tmpfs /tmp:size=1g --memory 4g "$CONVERTER_IMAGE"; }

# An image that was named must be there or be loaded; it is never built here, so that the test is about that one.
SERVER_IMAGE="${1:-${SERVER_IMAGE:-}}"
[ -n "$SERVER_IMAGE" ] || { SERVER_IMAGE=silicon-write:test; docker build -q -t "$SERVER_IMAGE" . >/dev/null; }
docker image inspect "$SERVER_IMAGE" >/dev/null 2>&1 || docker pull -q "$SERVER_IMAGE" >/dev/null
converter_image() {
  [ -n "${CONVERTER_IMAGE:-}" ] || { CONVERTER_IMAGE=silicon-write-converter:test; docker build -q -t "$CONVERTER_IMAGE" -f deploy/converter/Dockerfile . >/dev/null; }
  docker image inspect "$CONVERTER_IMAGE" >/dev/null 2>&1 || docker pull -q "$CONVERTER_IMAGE" >/dev/null
}
# A certificate for the name `postgres`, and who vouches for it, as Amazon does for its databases.
certificates() {
  mkdir -p "$folder/tls"
  (
    cd "$folder/tls"
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=made up for a test" -keyout authority.key -out rds.pem
    openssl req -newkey rsa:2048 -nodes -subj "/CN=postgres" -keyout server.key -out server.csr
    echo "subjectAltName=DNS:postgres,DNS:postgres-16" > names
    openssl x509 -req -in server.csr -CA rds.pem -CAkey authority.key -CAcreateserial -days 2 -extfile names -out server.crt
  ) >/dev/null 2>&1 || { echo "openssl couldn't make the test's certificates"; exit 1; }
  chmod 644 "$folder/tls/rds.pem"
}
postgres_server() { # name, image, where it keeps its data
  start "$1" --network-alias "$1" -e POSTGRES_PASSWORD=test -e POSTGRES_DB=write --tmpfs "$3" \
    -v "$folder/tls:/tls:ro" --entrypoint sh "$2" -c 'install -o postgres -m 600 /tls/server.key /tls/server.crt /tmp/ &&
      exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/tmp/server.crt -c ssl_key_file=/tmp/server.key'
  for _ in $(seq 1 60); do
    if docker exec "$(name "$1")" pg_isready -q -h 127.0.0.1 -U postgres; then return; fi
    sleep 0.5
  done
  echo "$1 didn't start"; exit 1
}
# Takes a database back to before the migrations 0012 to 0014, as the old server has it.
before_0012="alter table docs drop column indexed_seq, drop column event_seq, drop column access_version;
  drop table doc_events, doc_index_due, live_copies, live_presence, live_tickets, ting_watches, ting_receivers; alter table email_outbox drop column next_at; drop table files_to_delete, leases; delete from _sqlx_migrations where version >= 12"
# Where data is kept: Postgres and S3. And the container that sends the requests.
prepare_data() {
  certificates
  docker network create "$net" >/dev/null
  postgres_server postgres postgres:18-alpine /var/lib/postgresql
  start s3 --network-alias s3 -e COM_ADOBE_TESTING_S3MOCK_STORE_INITIAL_BUCKETS=write-files -e initialBuckets=write-files adobe/s3mock:4.7.0
  start node -v "$PWD/deploy/pods:/pods:ro" -v "$PWD/e2e/api/fixtures:/fixtures:ro" "$NODE_IMAGE" sleep 3600
  # The store needs some seconds until it answers, and the first test may be faster.
  for _ in $(seq 1 60); do
    if docker exec "$(name node)" node -e 'fetch("http://s3:9090/write-files").then(r => process.exit(r.ok ? 0 : 1), () => process.exit(1))'; then return; fi
    sleep 0.5
  done
  echo "s3 didn't start"; exit 1
}
# Everything but the backend.
prepare() {
  converter_image
  prepare_data
  start stand-ins --network-alias stand-ins -v "$PWD/deploy/pods:/pods:ro" "$NODE_IMAGE" node /pods/stand-ins.mjs
  converter
}
