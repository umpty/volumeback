[ -z "$(ls -A /to)" ] || { echo "the volume for the copy is not empty" >&2; exit 1; }
copy_tree /from /to "$1"
if [ -s /tmp/said ]; then
  kept=$(substance /from "$1")
  there=$(substance /to "$1")
  if [ "$kept" != "$there" ]; then
    tail -n 3 /tmp/said >&2
    exit 1
  fi
fi
