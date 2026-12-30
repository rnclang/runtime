# mkdir: creates the directory rcl_p and those on the way. The directory
# itself is created so that only the user of the session can use it, then
# gets the owner rcl_user and the group rcl_group, if any, and then the mode
# rcl_mode. Each new directory gets the label of the policy at once, because
# a later try does not label a directory that exists. A problem there is a
# warning. If another writer made something at rcl_p in the meantime, the
# script prints "found" and rcl_c, and the runtime looks at it.
rcl_known
rcl_parent "$rcl_p"
rcl_up=$rcl_d
rcl_a=$rcl_up
while [ ! -e "$rcl_a" ] && [ ! -L "$rcl_a" ]; do
	rcl_parent "$rcl_a"
	rcl_a=$rcl_d
done
if [ ! -d "$rcl_a" ]; then
	rcl_gone "$rcl_a"
	[ -n "$rcl_y" ] && rcl_absent "$rcl_a" 'cannot be created: a directory on the way '
	rcl_fail 5203 'cannot be created: something on the way is not a directory'
fi
# One directory after the other, from the top: a failure says whether one was
# created, and another writer can create the same ones at the same time.
while [ ! -d "$rcl_up" ]; do
	rcl_a=$rcl_up
	rcl_parent "$rcl_a"
	while [ ! -d "$rcl_d" ]; do
		rcl_a=$rcl_d
		rcl_parent "$rcl_a"
	done
	if mkdir "$rcl_a"; then
		rcl_c=1
		rcl_label "$rcl_a" label-way
	elif [ ! -d "$rcl_a" ]; then
		rcl_fail "$(rcl_why "$rcl_d")" 'cannot be created: a directory on the way cannot be created'
	fi
done
if ! (
	umask 077
	mkdir "$rcl_p"
); then
	if [ -e "$rcl_p" ] || [ -L "$rcl_p" ]; then
		printf 'found %s\n' "$rcl_c"
		exit 0
	fi
	rcl_fail "$(rcl_why "$rcl_up")" 'cannot be created'
fi
rcl_c=1
rcl_label "$rcl_p" label
if [ -n "$rcl_user$rcl_group" ]; then
	rcl_chown "$rcl_p" || rcl_fail 5202 'cannot get the owner or the group'
fi
# Four digits preserve an inherited set-group-ID bit, also on systems
# whose chmod would clear it. Five digits specify all permission bits.
if [ "${#rcl_mode}" = 4 ] && [ -g "$rcl_p" ]; then rcl_mode=2${rcl_mode#0}; fi
chmod "$rcl_mode" "$rcl_p" || rcl_fail 5202 'cannot get its mode'
