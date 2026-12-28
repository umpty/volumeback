set -euo pipefail
export LC_ALL=C

without_fractions() {
  if [ -n "${ROUGHLY:-}" ]; then sed -z 's/^\([0-9]*\)\.[0-9]*/\1/'; else cat; fi
}

# Everything that has to come back: names, content, owners, modes, times, hard
# links, attributes and access lists. The mode of a symbolic link means nothing
# and differs between file systems. A socket is of no use without its program.
# Each part goes into a variable first: a pipe inside a test hides its failure,
# and two digests that failed would be equal.
digest() {
  local options=(--create --file=- --format=posix --numeric-owner --acls --xattrs
    '--xattrs-include=*' --xattrs-exclude=security.selinux
    "--pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime${ROUGHLY:+,delete=mtime}")
  local files links
  if [ "$2" != . ]; then
    files=$(tar "${options[@]}" --directory="$1" -- "$2" 2> /tmp/tar | sha256sum | cut -d' ' -f1) || return 1
    printf '%s\n' "$files"
    return
  fi
  files=$(cd "$1" && find . -xdev ! -type l ! -type s -print0 | sort -z \
    | tar "${options[@]}" --no-recursion --null --files-from=- 2> /tmp/tar | sha256sum) || return 1
  links=$(cd "$1" && find . -xdev -type l -printf '%T@ %U:%G %p\n%l\0' | without_fractions | sort -z | sha256sum) || return 1
  printf '%s\n%s\n' "$files" "$links" | sha256sum | cut -d' ' -f1
}

# A digest that was made, and is not that of nothing.
digest_of() {
  local value
  if ! value=$(digest "$@") || [ "${#value}" != 64 ] || [ -n "${value//[0-9a-f]/}" ] \
    || [ "$value" = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 ]; then
    echo "the digest of $1 could not be made" >&2
    return 1
  fi
  printf '%s\n' "$value"
}

# Only names, kinds and content.
substance() {
  local kinds contents
  kinds=$(cd "$1" && find "$2" -xdev ! -type s -printf '%y %p\n%l\0' | sort -z | sha256sum) || return 1
  contents=$(cd "$1" && find "$2" -xdev -type f -print0 | sort -z | xargs -0 -r sha256sum | sha256sum) || return 1
  printf '%s\n%s\n' "$kinds" "$contents" | sha256sum | cut -d' ' -f1
}

attributes() {
  (
    cd "$1"
    find "$2" -xdev \( -type l -printf '%U:%G - %T@ l %p\0' \) \
      -o ! -type s -printf '%U:%G %m %T@ %y %p\0' | sort -z
  )
}

wrong_attributes() {
  comm -z -23 <(attributes "$1" "$3") <(attributes "$2" "$3")
}

drop_sockets() {
  find "$1" -xdev -type s -print0 | while IFS= read -r -d '' socket; do
    touch -r "${socket%/*}" /tmp/time
    rm -f -- "$socket"
    touch -r /tmp/time "${socket%/*}"
  done
}

# A shared folder of Docker Desktop forgets an owner that is set through an open
# file, which is how cp does it. By name it keeps it.
mend() {
  wrong_attributes "$1" "$2" "$3" > /tmp/wrong
  [ -s /tmp/wrong ] || return 0
  (
    cd "$2"
    perl -0 -ne '
      chomp;
      my ($user, $group, $mode, $kind, $path) = /^(\d+):(\d+) (\S+) \S+ (.) (.*)$/s or next;
      push @all, [$user, $group, $mode, $kind, $path];
      END {
        for (sort { ($a->[3] eq "d") <=> ($b->[3] eq "d") or $b->[4] cmp $a->[4] } @all) {
          my ($user, $group, $mode, $kind, $path) = @$_;
          if ($kind eq "l") { system("chown", "-h", "$user:$group", "--", $path); next }
          chmod(oct($mode) | 0700, $path) if $kind eq "d" or !(oct($mode) & 0200);
          chown($user, $group, $path);
          chmod(oct($mode), $path);
        }
      }' /tmp/wrong
  )
  wrong_attributes "$1" "$2" "$3" | sort -z -r -t' ' -k5 > /tmp/wrong
  (
    cd "$2"
    while IFS= read -r -d '' line; do
      rest=${line#* }
      rest=${rest#* }
      path=${rest#* }
      touch --no-create -h -d "@${rest%% *}" -- "${path#* }" || true
    done < /tmp/wrong
  )
}

# Tries it with a file of another user that is read-only.
is_forgetful() {
  local test=$1/.volumeback-test result=0
  rm -f /tmp/test
  echo test > /tmp/test
  chown 70:70 /tmp/test
  chmod 400 /tmp/test
  cp -a /tmp/test "$test" 2> /dev/null || true
  [ "$(stat -c '%u:%g %a' "$test" 2> /dev/null)" != "70:70 400" ] || result=1
  rm -f "$test"
  return "$result"
}

# Leaves the word of cp in /tmp/said. The caller compares, which finds more.
copy_tree() {
  local from=$1 to=$2 item=$3
  : > /tmp/said
  if [ "$item" = . ]; then
    (cd "$from" && find . -xdev -type d -print0) | (cd "$to" && xargs -0 -r mkdir -p --) 2>> /tmp/said || true
    is_forgetful "$to" && set -- --no-preserve=mode,ownership || set --
    cp -a --reflink=auto --one-file-system "$@" ${ONLY_ATTRIBUTES:+--attributes-only} "$from/." "$to/" 2>> /tmp/said || true
    drop_sockets "$to"
  else
    cp -a --reflink=auto ${ONLY_ATTRIBUTES:+--attributes-only} "$from/$item" "$to/$item" 2>> /tmp/said || true
  fi
  mend "$from" "$to" "$item" 2>> /tmp/said || true
  sync -f "$to" || true
}

clear_folder() {
  find "$1" -xdev -mindepth 1 -delete 2> /dev/null && return
  find "$1" -xdev -mindepth 1 -type d -exec chmod u+rwx {} +
  find "$1" -xdev -mindepth 1 -delete
}

# What differs in more than the parts of a second, or else in those.
first_wrong() {
  local seconds='s/^\([^ ]* [^ ]* [0-9]*\)\.[0-9]*/\1/' found
  found=$(comm -z -23 <(attributes "$1" "$3" | sed -z "$seconds" | sort -z) \
    <(attributes "$2" "$3" | sed -z "$seconds" | sort -z) | name_of_first)
  [ -n "$found" ] || found=$(wrong_attributes "$1" "$2" "$3" | name_of_first)
  printf '%s\n' "${found:-an attribute or access list}"
}

name_of_first() {
  sed -z -n '1s/^[^ ]* [^ ]* [^ ]* . //p' | tr -d '\0'
}
