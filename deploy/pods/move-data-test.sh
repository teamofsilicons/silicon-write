#!/usr/bin/env bash
# Goes through the move of the data as deploy/pods/README.md describes it, with made-up files that look like the old
# server's, odd ones included: files from its folder into the bucket, Postgres 16 into an empty Postgres 18.
# Needs Docker and openssl:  deploy/pods/move-data-test.sh [IMAGE]
source "$(dirname "$0")/lib.sh"

prepare_data
# The old server's database.
postgres_server postgres-16 postgres:16-alpine /var/lib/postgresql/data
address="$(database_url write postgres-16)"
server=postgres-16
program migrate
sql "$before_0012"
made_folder="$folder/old"
mkdir -p "$made_folder"
extra=(-v "$made_folder:/old:ro")

# The old folder and its rows. In the bucket everything must arrive under the same name.
docker run --rm --name "$(name make)" -v "$made_folder:/old" "$NODE_IMAGE" node -e '
  const { mkdirSync, writeFileSync } = require("fs"), { randomBytes } = require("crypto");
  const rows = [], say = text => String(text).replaceAll("\x27", "\x27\x27");
  const add = (n, bytes, type, filename) => {
    const id = `a_${String(n).padStart(4, "0")}${randomBytes(6).toString("hex")}`, path = `assets/${id.slice(2, 4)}/${id}`;
    mkdirSync(`/old/assets/${id.slice(2, 4)}`, { recursive: true });
    writeFileSync(`/old/${path}`, bytes);
    rows.push(`(\x27${id}\x27, null, \x27somebody\x27, \x27${say(type)}\x27, \x27${say(filename)}\x27, ${bytes.length}, \x27${path}\x27)`);
  };
  for (let n = 0; n < 3000; n++) add(n, randomBytes((n % 300) * 97), ["image/png", "image/svg+xml", "application/pdf"][n % 3], `picture ${n}.png`);
  add(9000, Buffer.alloc(0), "image/png", "empty.png");
  add(9001, randomBytes(30_000_000), "application/pdf", "large.pdf");
  add(9002, Buffer.from("text"), "", "");
  add(9003, Buffer.from("text"), "application/octet-stream", "🎉 Übersicht \"quoted\" it\x27s.docx".padEnd(300, "x"));
  mkdirSync("/old/assets/zz"); writeFileSync("/old/assets/zz/nobody", "a file without a row");
  writeFileSync("/old/rows.sql", `insert into assets (id, doc_id, owner_uuid, content_type, filename, size, path) values\n${rows.join(",\n")};`);
'
docker run --rm --name "$(name sums)" -v "$made_folder:/old" "$NODE_IMAGE" sh -c 'cd /old && find assets -type f -exec sha256sum {} + | sort > sums && chmod -R a+rX /old'
move() { program move-data --from /old "$@" 2>&1 | tee "$made_folder/said" | tail -1 | cut -c1-400; }
said() { grep -qF "$1" "$made_folder/said" || { echo "   NO  it did not say: $1"; cat "$made_folder/said"; exit 1; }; }
refused() { if move "$@"; then echo "   NO  it should have stopped"; exit 1; fi; }
in_bucket() { docker exec "$(name node)" node -e '
  fetch(`http://s3:9090/write-files/${process.argv[1]}`).then(async r => {
    const bytes = Buffer.from(await r.arrayBuffer());
    console.log(r.status === 200 ? require("crypto").createHash("sha256").update(bytes).digest("hex") : r.status);
  })' "$1"; }

refused; said "this database names no files"
echo "   ok  a database without files stops it"

docker exec -i "$(name postgres-16)" psql -U postgres -d write -q -v ON_ERROR_STOP=1 < "$made_folder/rows.sql"
rows="$(sql 'select count(*) from assets')"
sql "select path from assets order by path" > "$folder/order"
number() { sed -n "s/.*\"$1\":\([0-9]*\).*/\1/p" "$made_folder/said" | tail -1; }

# The first run is killed in the middle.
start broken-off "${as_pod[@]}" --tmpfs /tmp:size=16m "${settings[@]}" -e WRITE_DATABASE_URL="$address" "${extra[@]}" "$SERVER_IMAGE" move-data --from /old
some="$(sed -n 30p "$folder/order")"
for _ in $(seq 1 100); do [ "$(in_bucket "$some")" = 404 ] || break; done
docker kill "$(name broken-off)" >/dev/null || { echo "   NO  the first run was through before it could be killed"; exit 1; }
stop_now broken-off
refused; said "1 files in the old folder have no row (0 known: --known-extra)"
there="$(number there_already)"; copied="$(number copied)"
[ "$there" -gt 0 ] && [ "$copied" -gt 0 ] && [ $((copied + there)) = "$rows" ] || { echo "   NO  $copied copied and $there there already, of $rows"; exit 1; }
echo "   ok  after a break in the middle the next run copied the other $copied files ($there were there)"
echo "   ok  a file without a row stops it, until its number is named"
while read -r sum path; do
  if [ "$path" = assets/zz/nobody ]; then continue; fi
  [ "$(in_bucket "$path")" = "$sum" ] || { echo "   NO  $path is different"; exit 1; }
done < <(awk 'NR % 200 == 1' "$made_folder/sums")
echo "   ok  the bucket has the same bytes, read without Write"

move --known-extra 1
said "every file is in the bucket, with the same content"; said '"only_in_bucket":0'; said '"copied":0'; said "\"there_already\":$rows"
echo "   ok  all $rows files are compared, and another run copies nothing"

one="$(sql "select path from assets where size > 1000 order by path limit 1")"
before="$(in_bucket "$one")"
docker run --rm --name "$(name edit)" -v "$made_folder:/old" "$NODE_IMAGE" sh -c "cp -p /old/$one /old/kept && head -c \$(wc -c < /old/kept) /dev/urandom > /old/$one"
refused; said "is in the bucket with other content; nothing was replaced"
[ "$(in_bucket "$one")" = "$before" ]
echo "   ok  a file with other content stops it, and the bucket keeps what it had"

docker run --rm --name "$(name edit)" -v "$made_folder:/old" "$NODE_IMAGE" sh -c "echo longer >> /old/$one"
refused; said "and its row says"
echo "   ok  a file with another size than its row stops it"

docker run --rm --name "$(name edit)" -v "$made_folder:/old" "$NODE_IMAGE" sh -c "rm /old/$one"
refused --known-extra 1; said "1 files have a row but are not in the old folder (0 known: --known-missing)"
move --known-extra 1 --known-missing 1; said "every file is in the bucket"
echo "   ok  a file that is gone from the old folder is named, and only accepted when asked"

docker run --rm --name "$(name edit)" -v "$made_folder:/old" "$NODE_IMAGE" sh -c "mv /old/kept /old/$one && cd /old && find assets -type f -exec sha256sum {} + | sort | cmp - sums"
[ "$(sql 'select count(*) from assets')" = "$rows" ]
echo "   ok  the old folder and the rows are as they were"

# Until the old server stops, people go on: one doc is deleted for good, and a new picture comes.
deleted="$(sed -n 3p "$folder/order")"; new=assets/ab/a_ab0123456789
sql "delete from assets where path = '$deleted'; insert into assets (id, owner_uuid, content_type, filename, size, path) values ('a_ab0123456789', 'somebody', 'image/png', 'new.png', 3, '$new')"
docker run --rm --name "$(name edit)" -v "$made_folder:/old" "$NODE_IMAGE" sh -c "rm /old/$deleted && mkdir -p /old/assets/ab && printf new > /old/$new"
docker exec -e PGPASSWORD=test "$(name postgres)" sh -c 'pg_dump -h postgres-16 -U postgres write | psql -q -U postgres -v ON_ERROR_STOP=1 write >/dev/null'
server=postgres; address="$(database_url write)"
program migrate
move --known-extra 1
said "every file is in the bucket, with the same content"; said '"copied":1'; said "\"rows\":$rows"; said '"only_in_bucket":1'
[ "$(in_bucket "$deleted")" != 404 ]
echo "   ok  after copying Postgres 16 into 18 and migrating there, it brings the new file, and counts the one nobody needs any more"
echo "Passed: move-data"
