[ "$1" != . ] || clear_folder /to || true
copy_tree /from /to "$1"
if [ "$(digest /to "$1")" = "$2" ]; then echo equal
elif [ "$(ROUGHLY=yes digest /from "$1")" = "$(ROUGHLY=yes digest /to "$1")" ]; then echo roughly
elif [ "$(substance /from "$1")" = "$(substance /to "$1")" ]; then echo attributes; first_wrong /from /to "$1"
else echo different; tail -n 3 /tmp/said; fi
