# stat: describes rcl_p without following a link at its end, or prints
# "none" if nothing is there.
if [ -e "$rcl_p" ] || [ -L "$rcl_p" ]; then
	rcl_stat "$rcl_p" || rcl_fail 5204 'cannot be examined'
else
	rcl_gone "$rcl_p"
	[ -z "$rcl_y" ] || rcl_absent "$rcl_p"
	printf 'none\n'
fi
