find "$1" \( -type s -o -type p -o -type b -o -type c \) -print -quit
[ -d "$1" ] || exit 0
own=$(stat -c %d "$1")
find "$1" -xdev -mindepth 1 -type d -printf '%D %p\n' | awk -v own="$own" '$1 != own { print substr($0, length($1) + 2); exit }'
