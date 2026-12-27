# Process 1 of a build container. $1: most seconds, $2: least free KiB in /work,
# $3: most seconds until apvm brings the sources.
# It is root without any capability: the steps, another user, cannot touch it.
end=$((SECONDS + $1)); idle=$((SECONDS + $3)); echo ready
while :; do
  read -r -t 1 _; rc=$?
  [ $rc -ne 0 ] && [ $rc -le 128 ] && exit 0 # apvm let go of stdin, or is gone
  [ $SECONDS -ge $end ] && { echo deadline; exit 3; }
  # An engine can miss that apvm was gone before this started: then nobody comes
  [ -d /work/home ] && idle=
  [ -n "$idle" ] && [ $SECONDS -ge "$idle" ] && { echo unused; exit 5; }
  # free blocks, block size, all inodes (0: the file system has no fixed number), free inodes
  read -r blocks size inodes left <<<"$(stat -f -c '%a %S %c %d' /work)"
  # No answer, as when a step uses up all processes: nobody watches the disk
  [ -n "$left" ] || { echo unwatched; exit 5; }
  [ $((blocks * size / 1024)) -lt "$2" ] && { echo "disk $((blocks * size / 1024)) KiB"; exit 4; }
  [ "$inodes" -gt 0 ] && [ "$left" -lt 20000 ] && { echo "disk $left inodes"; exit 4; }
done
