#!/bin/sh
trap 'exit 0' TERM INT
schema=/data/schema
if [ ! -f "$schema" ]; then
  number=0
  while [ "$number" -lt 20 ]; do
    head -c 3000 /dev/urandom > "/data/row$number"
    number=$((number + 1))
  done
  mkdir -p "/data/deep/with space"
  echo one > "/data/deep/with space/first"
  ln "/data/deep/with space/first" /data/second
  ln -s ../nowhere /data/link
  chown 1234:999 /data/row3
  chmod 4711 /data/row4
  mkfifo /data/pipe
  touch -d '2001-02-03 04:05:06' /data/row5 /data/deep
  truncate -s 50M /data/holes
  setfattr -n user.note -v precious /data/row6 2> /dev/null
  setfacl -m u:1234:r /data/row8 2> /dev/null
  echo "$VERSION" > "$schema"
fi
found=$(cat "$schema")
if [ "$found" -gt "$VERSION" ]; then
  echo "the data has schema $found, which is newer than $VERSION"
  exit 1
fi
if [ "$found" -lt "$VERSION" ]; then
  rm -f /data/row1 /data/second
  echo migrated >> /data/row2
  chmod 600 /data/row4
  setfattr -x user.note /data/row6 2> /dev/null
  setfacl -b /data/row8 2> /dev/null
  echo "$VERSION" > "$schema"
fi
if [ "$BROKEN" = full ]; then
  cat /dev/zero > /data/more
  echo "the disk is full"
  exit 1
fi
if [ -n "$BROKEN" ]; then
  echo "table jobs is missing, and the password is $SECRET"
  exit 1
fi
touch /tmp/ready
while :; do
  sleep 1 &
  wait $!
done
