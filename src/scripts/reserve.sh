fallocate --length "$1" /to/room 2> /dev/null || head --bytes "$1" /dev/zero > /to/room
sync -f /to
