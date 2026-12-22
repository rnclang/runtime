# link: makes rcl_p a symbolic link to rcl_to. A link that points elsewhere
# is replaced in one step: a new link next to it takes its place with mv.
# Prints "same" or "changed".
rcl_parent "$rcl_p"
if [ -L "$rcl_p" ]; then
	rcl_t=$(readlink "$rcl_p" && printf .) || rcl_fail 5204 'is a link that cannot be read'
	if [ "${rcl_t%??}" = "$rcl_to" ]; then
		printf 'same\n'
		exit 0
	fi
	rcl_n=$rcl_d/.$(printf '%.200s' "${rcl_p##*/}").rcl.${rcl_m#rclmark-}
	ln -s -- "$rcl_to" "$rcl_n" || rcl_fail "$(rcl_why "$rcl_d")" 'cannot get a new link in its directory'
	rcl_variant
	# Without -T or -h, mv would move the new link into a directory that the
	# old link points to.
	if [ "$rcl_v" = g ]; then rcl_o=-fT; else rcl_o=-fh; fi
	if ! mv "$rcl_o" "$rcl_n" "$rcl_p"; then
		rm -f "$rcl_n"
		rcl_fail 5204 'cannot be replaced by the new link'
	fi
elif [ -e "$rcl_p" ]; then
	rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a symbolic link"
else
	[ -d "$rcl_d" ] || rcl_fail 5201 'cannot be created: its directory does not exist'
	ln -s -- "$rcl_to" "$rcl_p" || rcl_fail "$(rcl_why "$rcl_d")" 'cannot be created'
fi
printf 'changed\n'
