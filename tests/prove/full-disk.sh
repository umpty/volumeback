#!/usr/bin/env bash
set -euo pipefail

program=$(realpath "$1")
here=$(cd "$(dirname "$0")" && pwd)
image=$here/../cli/image
work=$(mktemp -d /tmp/volumeback-full-disk.XXXXXX)
name=volumeback-full-disk
outer=$(command -v docker)

cleanup() {
  "$outer" rm --force --volumes "$name" > /dev/null 2>&1 || true
  umount "$work/small" 2> /dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

mkdir -p "$work/small" "$work/run" "$work/app" "$work/shim"
truncate --size 1500M "$work/disk"
mkfs.ext4 -q -m 0 "$work/disk"
mount -o loop "$work/disk" "$work/small"
"$outer" run --detach --privileged --cpus 3 --memory 2g --pids-limit 1000 --name "$name" --volume "$work/small:/var/lib/docker" \
  --volume "$work/run:/shared" docker:29-dind dockerd --host unix:///shared/docker.sock > /dev/null

export DOCKER_HOST=unix://$work/run/docker.sock XDG_STATE_HOME=$work/small/state
for _ in $(seq 60); do
  docker version > /dev/null 2>&1 && break
  sleep 1
done
helper=$(sed -n 's/^ *"\(debian@sha256:[0-9a-f]*\)";$/\1/p' "$here/../../src/helper.rs")
docker pull --quiet "$helper" > /dev/null
for version in "1 " "2 " "3 full"; do
  read -r number broken <<< "$version"
  docker build --quiet --build-arg VERSION="$number" --build-arg BROKEN="$broken" --tag "app:$number" "$image" > /dev/null
done

cd "$work/app"
version() {
  printf 'services:\n  web:\n    image: app:%s\n    volumes: [data:/data]\nvolumes: {data: {}}\n' "$1" > compose.yaml
}
content() { docker exec app-web-1 sh -c 'cd /data && find . -type f -exec md5sum {} + | sort'; }
free() { df --block-size=1M --output=avail "$work/small" | tail -n 1; }
expect() {
  if [ "$1" != "$2" ]; then
    echo "$3: expected $1, got $2" >&2
    exit 1
  fi
}

version 1
docker compose up --detach --wait --quiet-pull 2> /dev/null
docker exec app-web-1 sh -c 'head -c 200000000 /dev/urandom > /data/large'
before=$(content)
begun=$(docker inspect --format '{{.State.StartedAt}}' app-web-1)

echo "== no room for the copy"
fallocate --length "$(($(free) - 200))M" "$work/small/filler"
version 2
code=0
"$program" update app --no-pull --settle 1s 2> "$work/said" || code=$?
cat "$work/said"
expect 1 "$code" "the exit code"
grep -q "the copies need" "$work/said"
expect "$begun" "$(docker inspect --format '{{.State.StartedAt}}' app-web-1)" "the start of the application"
rm "$work/small/filler"

echo "== the disk fills up while the copy is made"
begun=$(date +%s)
code=0
RUN_BEFORE="target=/from,type" RUN="fallocate --length $(($(free) - 50))M $work/small/filler" SHIM=$work/shim REAL_DOCKER=$outer \
  PATH="$image:$PATH" "$program" update app --no-pull --settle 1s 2> "$work/said" || code=$?
cat "$work/said"
expect 1 "$code" "the exit code"
grep -q "No space left" "$work/said"
expect "$before" "$(content)" "the data"
expect 1 "$(docker exec app-web-1 cat /data/schema)" "the version"
rm "$work/small/filler"

echo "== the new version fills the disk"
version 3
code=0
"$program" update app --no-pull --settle 1s --timeout 60s || code=$?
expect 1 "$code" "the exit code"
expect "$before" "$(content)" "the data"
expect 1 "$(docker exec app-web-1 cat /data/schema)" "the version"
"$program" list app
echo "a full disk loses nothing"
