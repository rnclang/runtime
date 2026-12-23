# receive: the first of the calls that write a stream to the file rcl_p.
# Makes a new file next to it, which only the user of the session can read,
# and fills it with the rest of the input or, if rcl_from is set, with the
# content of that file. Prints the path of the new file, a NUL and its size.
# Nothing here changes rcl_p: the runtime knows how many bytes it sent, and
# write.sh puts the new file in place only then. A call that fails or is
# ended removes the new file, and ends with 144 if it cannot.
rcl_nt=
trap 'rcl_drop || exit 144' EXIT
trap 'exit 143' TERM HUP INT PIPE
if [ -n "$rcl_from" ]; then
	[ -e "$rcl_from" ] || rcl_absent "$rcl_from" "cannot get its content: $rcl_from "
	[ -f "$rcl_from" ] || rcl_fail 5203 "cannot get its content: $rcl_from is $(rcl_kind "$rcl_from"), not a regular file"
	{ true <"$rcl_from"; } 2>/dev/null || rcl_fail 5202 "cannot get its content: $rcl_from cannot be read"
fi
rcl_parent "$rcl_p"
rcl_temp "$rcl_p" "$rcl_d"
rcl_nt=$rcl_t rcl_t=
if [ -n "$rcl_from" ]; then
	cat "$rcl_from" >"$rcl_nt" || rcl_fail 5204 "cannot get the content of $rcl_from in a new file"
else
	cat >"$rcl_nt" || rcl_fail 5204 'cannot get its content in a new file'
fi
rcl_info "$rcl_nt" || rcl_fail 5204 'cannot be examined'
printf '%s\0%s\n' "$rcl_nt" "$rcl_z" || exit 1
rcl_nt=
