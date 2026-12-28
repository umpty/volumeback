case "$2" in
  '' | *[!0-9a-f]*) echo "there is no digest of the copy to compare with" >&2; exit 1 ;;
esac
[ "$1" != . ] || clear_folder /to || true
copy_tree /from /to "$1"
now=$(digest_of /to "$1")
if [ "$now" = "$2" ]; then echo equal; exit 0; fi
copy=$(ROUGHLY=yes digest_of /from "$1")
written=$(ROUGHLY=yes digest_of /to "$1")
if [ "$copy" = "$written" ]; then echo roughly; exit 0; fi
kept=$(substance /from "$1")
there=$(substance /to "$1")
if [ "$kept" = "$there" ]; then echo attributes; first_wrong /from /to "$1"
else echo different; tail -n 3 /tmp/said; fi
