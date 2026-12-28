# Without the content, so that it takes neither time nor room.
beside=/beside
[ "$1" != . ] || [ "$(stat -c %d /beside)" = "$(stat -c %d /from)" ] || beside=/inside
place=$beside/$2
tidy() {
  [ ! -e "$place" ] || clear_folder "$place" || true
  [ ! -e "$place" ] || rmdir "$place"
}
trap tidy EXIT
tidy
mkdir /tmp/copy "$place"
ONLY_ATTRIBUTES=yes copy_tree /from /tmp/copy "$1"
copy_tree /tmp/copy "$place" "$1"
if [ "$(ROUGHLY=yes digest /tmp/copy "$1")" = "$(ROUGHLY=yes digest "$place" "$1")" ]; then echo equal
else echo different; first_wrong /tmp/copy "$place" "$1"; fi
