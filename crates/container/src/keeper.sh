# Process 1 of a build container. $1: most seconds, $2: least free KiB,
# $3: most seconds until apvm brings the sources, $4: the folder of the build.
# It is root without any capability: the steps, another user, cannot touch it.
echo ready
# Counted, not read from a clock: that one can jump
seconds=0
while :; do
  read -r -t 1 _; rc=$?
  [ $rc -ne 0 ] && [ $rc -le 128 ] && exit 0 # apvm let go of stdin, or is gone
  seconds=$((seconds + 1))
  [ $seconds -ge "$1" ] && { echo deadline; exit 3; }
  # An engine can miss that apvm was gone before this started: then nobody comes
  [ -d "$4/home" ] && came=yes
  [ -z "$came" ] && [ $seconds -ge "$3" ] && { echo unused; exit 5; }
  # free blocks, block size, all inodes (0: the file system has no fixed number), free inodes
  read -r blocks size inodes left <<<"$(stat -f -c '%a %S %c %d' "$4")"
  # Nobody watches the disk. bash ends by itself, after 15 s, when a step has
  # used up all processes and `stat` cannot start
  [ -n "$left" ] || { echo unwatched; exit 5; }
  [ $((blocks * size / 1024)) -lt "$2" ] && { echo "disk $((blocks * size / 1024)) KiB"; exit 4; }
  [ "$inodes" -gt 0 ] && [ "$left" -lt 20000 ] && { echo "disk $left inodes"; exit 4; }
done
