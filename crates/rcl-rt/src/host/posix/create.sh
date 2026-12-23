# create: makes the regular file rcl_p with the rest of the input, rcl_size
# bytes, if nothing has the path (operations.md, section 5.2). The steps: a
# new file in its directory, which only the user of the session can read; its
# content; the owner rcl_user and the group rcl_group, if any; the mode
# rcl_mode; a flush; a hard link to the path with ln, which fails if something
# has the path; the removal of the new file under its own name; the label of
# the policy. A problem after the link is a warning. Prints "new",
# or "exists" and the content of the regular file that has the path, before or
# because another run made it first. A file is never replaced.
rcl_nt=
trap rcl_drop EXIT
trap 'exit 143' TERM HUP INT
# rcl_existing: if something has the path, prints "exists" and the content
# of the regular file and ends the script, or fails for another kind.
rcl_existing() {
	if [ -L "$rcl_p" ] || [ -e "$rcl_p" ]; then
		[ -f "$rcl_p" ] || rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a regular file"
		[ -r "$rcl_p" ] || rcl_fail 5202 'cannot be read'
		printf 'exists\n'
		cat "$rcl_p" || rcl_fail 5204 'cannot be read'
		exit 0
	fi
}
rcl_existing
rcl_parent "$rcl_p"
[ -d "$rcl_d" ] || rcl_absent "$rcl_d" 'cannot be created: its directory '
rcl_known
rcl_temp "$rcl_p" "$rcl_d"
rcl_nt=$rcl_t rcl_t=
cat >"$rcl_nt" || rcl_fail 5204 'cannot get its content in a new file'
rcl_info "$rcl_nt" || rcl_fail 5204 'cannot be examined'
[ "$rcl_z" = "$rcl_size" ] || rcl_fail 5204 'did not get its whole content: the input ended early'
if [ -n "$rcl_user$rcl_group" ]; then
	rcl_chown "$rcl_nt" || rcl_fail 5202 'cannot give its owner and group to a new file'
fi
if rcl_blind "$rcl_mode"; then
	sync "$rcl_nt" || rcl_fail 5204 'cannot flush a new file'
fi
chmod "$rcl_mode" "$rcl_nt" || rcl_fail 5202 'cannot give its mode to a new file'
rcl_blind "$rcl_mode" || sync "$rcl_nt" || rcl_fail 5204 'cannot flush a new file'
if ln "$rcl_nt" "$rcl_p" 2>/dev/null; then
	rm -f "$rcl_nt"
	rcl_nt=
	printf 'new\n'
	rcl_label "$rcl_p" label
	rcl_w=$(sync "$rcl_d" 2>&1) || rcl_warn sync "$rcl_w"
	exit 0
fi
# Another run made the file first: its value counts.
rcl_existing
rcl_fail "$(rcl_why "$rcl_d")" 'cannot be linked to a new file'
