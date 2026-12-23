# link: makes rcl_p a symbolic link to rcl_to. A link that points elsewhere
# is replaced in one step: a new link next to it takes its place with mv.
# Prints "same" or "changed".
rcl_parent "$rcl_p"
if [ -L "$rcl_p" ]; then
	rcl_t=$(readlink -n "$rcl_p" && printf .) || rcl_fail 5204 'is a link that cannot be read'
	if [ "${rcl_t%?}" = "$rcl_to" ]; then
		printf 'same\n'
		exit 0
	fi
	rcl_beside "$rcl_p" "$rcl_d"
	rcl_nt=$rcl_h
	ln -s -- "$rcl_to" "$rcl_nt" || rcl_fail "$(rcl_why "$rcl_d")" 'cannot get a new link in its directory'
	rcl_variant
	# Without -T or -h, mv would move the new link into a directory that the
	# old link points to.
	if [ "$rcl_v" = g ]; then rcl_o=-fT; else rcl_o=-fh; fi
	if ! rcl_w=$(mv "$rcl_o" "$rcl_nt" "$rcl_p" 2>&1); then
		# The mv of BusyBox does not replace a link that leads to itself.
		# Nothing can use such a link, so it can be gone for a moment.
		rcl_y=
		[ -e "$rcl_p" ] || rcl_gone "$rcl_p"
		if [ "$rcl_y" != 5204 ] || ! rm -f "$rcl_p"; then
			rm -f "$rcl_nt"
			rcl_fail 5204 "cannot be replaced by the new link: ${rcl_w%%"$rcl_nl"*}"
		fi
		if ! mv "$rcl_o" "$rcl_nt" "$rcl_p"; then
			ln -s -- "${rcl_t%?}" "$rcl_p"
			rm -f "$rcl_nt"
			rcl_fail 5204 'cannot be replaced by the new link'
		fi
	fi
elif [ -e "$rcl_p" ]; then
	rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a symbolic link"
else
	[ -d "$rcl_d" ] || rcl_absent "$rcl_d" 'cannot be created: its directory '
	ln -s -- "$rcl_to" "$rcl_p" || rcl_fail "$(rcl_why "$rcl_d")" 'cannot be created'
fi
printf 'changed\n'
