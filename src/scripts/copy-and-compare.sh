[ -z "$(ls -A /to)" ] || { echo "the volume for the copy is not empty" >&2; exit 1; }
copy_tree /from /to "$1"
digest /from "$1" > /tmp/from & reading=$!
digest /to "$1" > /tmp/to
wait "$reading"
if cmp -s /tmp/from /tmp/to; then echo equal; cat /tmp/to
elif [ "$(substance /from "$1")" = "$(substance /to "$1")" ]; then echo attributes; first_wrong /from /to "$1"
else echo different; tail -n 3 /tmp/said; fi
