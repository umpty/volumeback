[ -z "$(ls -A /to)" ] || { echo "the volume for the copy is not empty" >&2; exit 1; }
copy_tree /from /to "$1"
digest_of /from "$1" > /tmp/from & reading=$!
digest_of /to "$1" > /tmp/to
wait "$reading"
if cmp -s /tmp/from /tmp/to; then echo equal; cat /tmp/to; exit 0; fi
kept=$(substance /from "$1")
there=$(substance /to "$1")
if [ "$kept" = "$there" ]; then echo attributes; first_wrong /from /to "$1"
else echo different; tail -n 3 /tmp/said; fi
