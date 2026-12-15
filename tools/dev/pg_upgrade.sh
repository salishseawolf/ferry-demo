#!/usr/bin/env bash
# Moves the dev database to a new major Postgres (`mise run dev:pg-upgrade`),
# once compose.yaml pins it: the new image keeps its data in a directory of
# its own (/var/lib/postgresql/<major>), and won't make one while the old
# major's is beside it.
#
# Dumps the database from the Postgres it was made by (the image compose.yaml
# pinned for that major, found in git), restores the dump into the new one,
# and compares every table's row count. The old directory is kept until you
# remove it (the command is printed at the end), and so is the dump, in
# dumps/. Stop the dev environment first (mise run dev:down).
#
#   VOLUME=…  the volume to upgrade (default: ferry-demo_pgdata, compose's)
set -euo pipefail
cd "$(dirname "$0")/../.."

new=$(grep -m1 -o 'docker.io/library/postgres:[^ ]*' compose.yaml)
# Compose names volumes <project>_<volume>.
vol=${VOLUME:-ferry-demo_pgdata}
podman volume exists "$vol" || { echo "pg_upgrade: no volume $vol: nothing to upgrade" >&2; exit 1; }
if [[ -n $(podman ps -q --filter volume="$vol") ]]; then
  echo "pg_upgrade: $vol is in use: stop the dev environment first (mise run dev:down)" >&2
  exit 1
fi

# What the volume holds, as the new image sees it.
on_vol() { podman run --rm -v "$vol:/var/lib/postgresql" --entrypoint sh "$new" -c "$1"; }
new_major=$(on_vol 'echo $PG_MAJOR')
old_major=$(on_vol 'cat /var/lib/postgresql/*/docker/PG_VERSION 2>/dev/null || true' | sort -n | head -1)
if [[ -z $old_major ]]; then
  echo "pg_upgrade: $vol holds no database: mise run dev makes a new one" >&2
  exit 1
elif [[ $old_major == "$new_major" ]]; then
  echo "pg_upgrade: $vol is already on Postgres $new_major"
  exit 0
elif on_vol "test -s /var/lib/postgresql/$new_major/docker/PG_VERSION"; then
  # The new image won't make one beside the old, so an earlier run did.
  echo "pg_upgrade: $vol already has a Postgres $new_major database, from an earlier run." >&2
  echo "If that run said Done, the upgrade is finished, and the old data can go:" >&2
  echo "  podman run --rm -v $vol:/var/lib/postgresql --entrypoint rm $new -rf /var/lib/postgresql/$old_major" >&2
  echo "If it stopped partway, remove the new data instead, and run this again:" >&2
  echo "  podman run --rm -v $vol:/var/lib/postgresql --entrypoint rm $new -rf /var/lib/postgresql/$new_major" >&2
  exit 1
fi

# The image compose.yaml last pinned for the old major.
old=$(git log -p -G "postgres:$old_major@" -- compose.yaml \
  | grep -m1 -o "docker.io/library/postgres:$old_major@sha256:[0-9a-f]*" || true)
[[ -n $old ]] || { echo "pg_upgrade: no Postgres $old_major image in compose.yaml's history" >&2; exit 1; }

# Each server on 127.0.0.1:5434, clear of the dev environment's 5432. The
# clients are the new version's, as its pg_dump reads older servers.
db=ferry-pg-upgrade
stop() { podman stop -t 5 "$db" >/dev/null 2>&1 || true; }
trap stop EXIT
pg() { podman run --rm -i --network host -e PGPASSWORD=ferry "$new" "$@"; }
# start IMAGE MOUNT
start() {
  podman run -d --rm --name "$db" --network host --mount "$2" \
    -e POSTGRES_USER=ferry -e POSTGRES_PASSWORD=ferry -e POSTGRES_DB=ferry \
    "$1" -c port=5434 -c listen_addresses=127.0.0.1 >/dev/null
  # Over TCP: the server the image runs for its first-start setup listens
  # on the socket only, and the real one comes up after it.
  until pg pg_isready -q -h 127.0.0.1 -p 5434 -U ferry -d ferry; do
    if ! podman container exists "$db"; then
      echo "pg_upgrade: $1 stopped before it was ready" >&2
      exit 1
    fi
    sleep 1
  done
}
psql() { pg psql -h 127.0.0.1 -p 5434 -U ferry -d ferry -qAtX -v ON_ERROR_STOP=1 "$@"; }
# Every table's exact row count.
counts() {
  psql <<'SQL'
select format('%I.%I', table_schema, table_name),
       (xpath('/row/c/text()', query_to_xml(
         format('select count(*) as c from %I.%I', table_schema, table_name),
         false, true, '')))[1]::text
from information_schema.tables
where table_type = 'BASE TABLE'
  and table_schema not in ('pg_catalog', 'information_schema')
order by 1;
SQL
}

echo "Dumping the Postgres $old_major database ($old)"
start "$old" "type=volume,src=$vol,dst=/var/lib/postgresql"
mkdir -p dumps
f="dumps/ferry-pg$old_major-$(date -u +%Y%m%dT%H%MZ).dump"
pg pg_dump -h 127.0.0.1 -p 5434 -U ferry -d ferry -Fc -Z 6 > "$f.part"
mv "$f.part" "$f"
before=$(counts)
stop

echo "Restoring it into Postgres $new_major ($new)"
# Given only its own directory: it refuses to make a database while it can
# see the old one.
on_vol "mkdir -p /var/lib/postgresql/$new_major"
start "$new" "type=volume,src=$vol,dst=/var/lib/postgresql/$new_major,subpath=$new_major"
pg pg_restore -h 127.0.0.1 -p 5434 -U ferry -d ferry --exit-on-error < "$f"
psql -c 'analyze'
after=$(counts)
stop

if [[ $before != "$after" ]]; then
  echo "pg_upgrade: the row counts differ (before, after):" >&2
  diff <(echo "$before") <(echo "$after") >&2 || true
  exit 1
fi
echo "Done: $(wc -l <<< "$after") tables, the same rows. The dump is $f."
echo "mise run dev starts on Postgres $new_major. Once it looks right, remove the old data:"
echo "  podman run --rm -v $vol:/var/lib/postgresql --entrypoint rm $new -rf /var/lib/postgresql/$old_major"
