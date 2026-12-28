# Without the content, so that it takes neither time nor room.
beside=/beside
if [ "$1" = . ]; then
  there=$(stat -c %d /beside)
  here=$(stat -c %d /from)
  [ "$there" = "$here" ] || beside=/inside
fi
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
made=$(ROUGHLY=yes digest_of /tmp/copy "$1")
put=$(ROUGHLY=yes digest_of "$place" "$1")
if [ "$made" = "$put" ]; then echo equal
else echo different; first_wrong /tmp/copy "$place" "$1"; fi
