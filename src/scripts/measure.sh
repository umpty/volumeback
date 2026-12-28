for path in "$@"; do
  if [ -f "$path" ]; then kind=file
  elif [ -d "$path" ]; then kind=folder
  else echo "other 0 0 1 0"; continue; fi
  bytes=$({ du --summarize --one-file-system --block-size=1 -- "$path" || true; } 2> /dev/null | cut -f1)
  inodes=$({ du --summarize --one-file-system --inodes -- "$path" || true; } 2> /dev/null | cut -f1)
  systems=$({ find "$path" -xdev -printf '%D\n' || true; } 2> /dev/null | sort -u | wc -l)
  room=$(df --block-size=1 --output=avail -- "$path" | tail -n 1)
  echo "$kind ${bytes:-0} ${inodes:-0} $systems $room"
done
df --block-size=1 --output=avail,iavail,itotal /room | tail -n 1
