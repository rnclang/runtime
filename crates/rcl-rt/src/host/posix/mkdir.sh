# mkdir: creates the directory rcl_p and those on the way. The directory
# itself is created so that only the user of the session can use it, then
# gets the owner and group rcl_own, if any, and then the mode rcl_mode.
rcl_parent "$rcl_p"
rcl_up=$rcl_d
rcl_a=$rcl_up
while [ ! -e "$rcl_a" ] && [ ! -L "$rcl_a" ]; do
	rcl_parent "$rcl_a"
	rcl_a=$rcl_d
done
[ -d "$rcl_a" ] || rcl_fail 5203 'cannot be created: something on the way is not a directory'
if [ "$rcl_a" != "$rcl_up" ]; then
	mkdir -p "$rcl_up" || rcl_fail "$(rcl_why "$rcl_a")" 'cannot be created: a directory on the way cannot be created'
	rcl_c=1
fi
(
	umask 077
	mkdir "$rcl_p"
) || rcl_fail "$(rcl_why "$rcl_up")" 'cannot be created'
rcl_c=1
if [ -n "$rcl_own" ]; then
	chown "$rcl_own" "$rcl_p" || rcl_fail 5202 'cannot get the owner or the group'
fi
chmod "$rcl_mode" "$rcl_p" || rcl_fail 5202 'cannot get its mode'
