# attrs: gives rcl_p the owner and group rcl_own, then the mode rcl_mode.
# Either can be empty.
if [ -n "$rcl_own" ]; then
	chown "$rcl_own" "$rcl_p" || rcl_fail 5202 'cannot get the owner or the group'
	rcl_c=1
fi
if [ -n "$rcl_mode" ]; then
	chmod "$rcl_mode" "$rcl_p" || rcl_fail 5202 'cannot get its mode'
fi
