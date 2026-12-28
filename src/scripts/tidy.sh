for place in "/beside/$1" "/inside/$1"; do
  if [ -d "$place" ]; then
    clear_folder "$place"
    rmdir "$place"
  fi
done
