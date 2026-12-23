# remove: removes rcl_p if it is of the kind rcl_k: "file" for a regular
# file or a link, "dir" for an empty directory. Prints "removed" or
# "absent".
if [ ! -e "$rcl_p" ] && [ ! -L "$rcl_p" ]; then
	rcl_gone "$rcl_p"
	[ -z "$rcl_y" ] || rcl_absent "$rcl_p"
	printf 'absent\n'
	exit 0
fi
rcl_parent "$rcl_p"
if [ "$rcl_k" = file ]; then
	[ -L "$rcl_p" ] || [ -f "$rcl_p" ] || rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a file or a link"
	rm -f "$rcl_p" || rcl_fail "$(rcl_why "$rcl_d")" 'cannot be removed'
else
	[ -d "$rcl_p" ] && [ ! -L "$rcl_p" ] || rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a directory"
	for rcl_f in "$rcl_p"/* "$rcl_p"/.*; do
		rcl_l=${rcl_f##*/}
		if [ "$rcl_l" = . ] || [ "$rcl_l" = .. ]; then continue; fi
		if [ -e "$rcl_f" ] || [ -L "$rcl_f" ]; then rcl_fail 5204 'is a directory that is not empty'; fi
	done
	rmdir "$rcl_p" || rcl_fail "$(rcl_why "$rcl_d")" 'cannot be removed'
fi
printf 'removed\n'
