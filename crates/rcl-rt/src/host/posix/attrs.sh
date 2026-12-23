# attrs: gives rcl_p the owner rcl_user and the group rcl_group, then the
# mode rcl_mode. Each can be empty.
if [ -n "$rcl_user$rcl_group" ]; then
	rcl_known
	rcl_chown "$rcl_p" || rcl_fail 5202 'cannot get the owner or the group'
	rcl_c=1
fi
if [ -n "$rcl_mode" ]; then
	chmod "$rcl_mode" "$rcl_p" || rcl_fail 5202 'cannot get its mode'
fi
