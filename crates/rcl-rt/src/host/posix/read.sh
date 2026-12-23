# read: the size of the regular file rcl_p in one line, and its content after
# the mark "go".
[ -e "$rcl_p" ] || rcl_fail 5201 'does not exist'
[ -f "$rcl_p" ] || rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a regular file"
{ true <"$rcl_p"; } 2>/dev/null || rcl_fail 5202 'cannot be read'
rcl_info "$rcl_p" || rcl_fail 5204 'cannot be examined'
printf '%s\n' "$rcl_z"
rcl_go
cat "$rcl_p" || rcl_fail 5204 'could not be read to its end'
